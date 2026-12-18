//! A bounded `mongosh`-style command parser.
//!
//! Parses the subset of the Mongo shell HuginnDB's query editor supports:
//!
//! ```text
//! db.<collection>.<method>(<args>) [.sort({…})] [.limit(n)] [.skip(n)] [.projection({…})]
//!     [.collation({…})] [.hint("name" | {…})]
//! ```
//!
//! It is deliberately *not* a JavaScript engine — it understands a fixed set of
//! collection methods and a relaxed-JSON argument grammar (unquoted keys, single
//! quotes, trailing commas) plus the common BSON constructors (`ObjectId(...)`,
//! `ISODate(...)`/`new Date(...)`, `NumberLong/Int/Double/Decimal(...)`, `UUID(...)`). Those
//! constructors are lowered to Extended JSON-shaped BSON via the same path as
//! [`super::values::json_to_bson`], so the document model stays in one place.
//!
//! Anything outside the grammar (an unknown method, JS expressions, variable
//! references) is rejected with a clear [`AppError::InvalidInput`] rather than
//! silently mis-parsed.

use crate::db::sql::{StmtClass, Verbs};
use crate::error::{AppError, AppResult};
use mongodb::bson::{Bson, Document};
use std::str::FromStr;

/// The collection operation a parsed statement maps to.
#[derive(Debug, Clone, PartialEq)]
pub enum MongoOp {
    Find {
        filter: Document,
        projection: Option<Document>,
        sort: Option<Document>,
        limit: Option<i64>,
        skip: Option<i64>,
        /// `.collation({ locale: …, strength: … })` — changes how strings
        /// compare in the filter *and* the sort. See `query::collation_from_doc`.
        ///
        /// Boxed, like `hint`: both are rare, and inline they made `Find` more
        /// than twice the size of every other variant (clippy's
        /// `large_enum_variant`), which every `MongoOp` would then carry.
        collation: Option<Box<Document>>,
        /// `.hint("index_name")` or `.hint({ field: 1 })`.
        hint: Option<Box<Bson>>,
        /// `findOne` — caps the result at a single document.
        one: bool,
    },
    Aggregate {
        pipeline: Vec<Document>,
    },
    Count {
        filter: Document,
    },
    Distinct {
        field: String,
        filter: Document,
    },
    InsertOne {
        doc: Document,
    },
    InsertMany {
        docs: Vec<Document>,
    },
    UpdateOne {
        filter: Document,
        update: UpdateSpec,
    },
    UpdateMany {
        filter: Document,
        update: UpdateSpec,
    },
    ReplaceOne {
        filter: Document,
        replacement: Document,
    },
    DeleteOne {
        filter: Document,
    },
    DeleteMany {
        filter: Document,
    },
    /// `createIndex(keys, options?)`. Both halves stay plain `Document`s: the
    /// entry that goes into `createIndexes` is assembled by
    /// [`super::indexes::index_entry`], the same builder the index manager's
    /// [`super::indexes::NewMongoIndexSpec`] delegates to once it has parsed
    /// its own source-text fields.
    CreateIndex {
        keys: Document,
        options: Document,
    },
    /// `dropIndex(name)`.
    DropIndex {
        name: String,
    },
    /// `hideIndex(name)` / `unhideIndex(name)` — the reversible rehearsal for a
    /// drop (see `db/mongo/indexes.rs`), so both spellings share one variant.
    SetIndexHidden {
        name: String,
        hidden: bool,
    },
    /// `drop()` — drops the whole collection (or view: on MongoDB the two share
    /// one namespace, and `drop()` is the documented way to remove either).
    DropCollection,
    /// `renameCollection(to)`, within the same database — the form `mongosh`
    /// itself accepts. A cross-database move is deliberately not expressible:
    /// a collection name may contain dots (`system.views`, `logs.2024`), so
    /// reading a qualified `"otherDb.coll"` as a move would make
    /// `renameCollection("logs.2024")` silently mean something else. That
    /// operation lives in the explorer's rename dialog.
    RenameCollection {
        to: String,
    },
}

impl MongoOp {
    /// What this operation does, in the same vocabulary
    /// [`crate::db::sql::verbs`] answers in for SQL.
    ///
    /// This is the *only* place a mongosh statement's verbs — and so its tier —
    /// are decided; [`crate::db::classify::verbs_of`] is what routes to it, and
    /// every enforcement point goes through that. The match is exhaustive on
    /// purpose: adding an operation without saying what it does must be a
    /// build error, because the failure mode of guessing is a `data`
    /// connection reaching DDL — a privilege escalation introduced by a new
    /// grammar rule rather than by a permission change.
    pub fn verbs(&self) -> Verbs {
        match self {
            // An aggregation reads unless it ends in a write stage. `$out`
            // creates or *replaces* a whole collection, which is what `CREATE
            // TABLE … AS` / `DROP` get on the SQL side; `$merge` inserts the
            // documents it has no match for and updates the ones it has. Both
            // used to be classified as a read by the `aggregate` method name
            // alone, and `query::execute` runs the pipeline as given — so a
            // read-only connection could overwrite a collection.
            MongoOp::Aggregate { pipeline } => match super::aggregation::write_stage(pipeline) {
                Some((_, "$out")) => Verbs::DDL,
                Some(_) => Verbs::INSERT | Verbs::UPDATE,
                None => Verbs::SELECT,
            },
            MongoOp::Find { .. } | MongoOp::Count { .. } | MongoOp::Distinct { .. } => {
                Verbs::SELECT
            }
            MongoOp::InsertOne { .. } | MongoOp::InsertMany { .. } => Verbs::INSERT,
            // Replacing a document's body is an update of that document: the
            // `_id` stays, and so does its place in the collection.
            MongoOp::UpdateOne { .. } | MongoOp::UpdateMany { .. } | MongoOp::ReplaceOne { .. } => {
                Verbs::UPDATE
            }
            MongoOp::DeleteOne { .. } | MongoOp::DeleteMany { .. } => Verbs::DELETE,
            // Indexes and namespaces are schema. `createIndex` is the one that
            // looks like data at a glance and is not: it changes what the
            // collection *is*, and it is the tier `CREATE INDEX` already gets
            // from `db::sql::classify` on every SQL driver.
            MongoOp::CreateIndex { .. }
            | MongoOp::DropIndex { .. }
            | MongoOp::SetIndexHidden { .. }
            | MongoOp::DropCollection
            | MongoOp::RenameCollection { .. } => Verbs::DDL,
        }
    }

    /// The write tier this operation requires — derived from [`Self::verbs`],
    /// so the two cannot disagree.
    pub fn class(&self) -> StmtClass {
        self.verbs().class()
    }

    /// Whether this operation only reads (so the executor fetches a result set
    /// rather than reporting an affected-row count).
    pub fn is_read(&self) -> bool {
        self.class() == StmtClass::Read
    }

    /// Whether this is an `updateMany` / `deleteMany` with an empty filter — a
    /// whole-collection mutation.
    ///
    /// The MongoDB half of [`crate::db::sql::is_unfiltered_write`]'s guard-rail,
    /// which the MCP connector refuses at every tier. `{}` is the only filter
    /// that matches everything by accident: an AI client that means it can say
    /// so with a predicate that is trivially true (`{_id: {$exists: true}}`),
    /// the way the SQL side asks for `WHERE 1=1`.
    ///
    /// `drop()` is deliberately *not* included. It is unambiguous about its
    /// scope — nobody writes `drop()` meaning "some documents" — and it is
    /// already behind the strictest tier, exactly like `DROP TABLE`, which the
    /// SQL guard doesn't touch either.
    pub fn is_unfiltered_write(&self) -> bool {
        match self {
            MongoOp::UpdateMany { filter, .. } | MongoOp::DeleteMany { filter } => {
                filter.is_empty()
            }
            _ => false,
        }
    }
}

/// A fully parsed `db.collection.method(...)` statement.
#[derive(Debug, Clone, PartialEq)]
pub struct ParsedCommand {
    pub collection: String,
    pub op: MongoOp,
}

/// The `update` argument of `updateOne`/`updateMany`: either a plain
/// modification document (`{ $set: {...} }`, operator expressions only) or an
/// aggregation-pipeline update (`[ { $set: {...} }, … ]`) — valid in native
/// MongoDB since 4.2 and mirrored here as
/// [`mongodb::options::UpdateModifications`]'s two variants, kept as our own
/// plain-BSON type (like [`MongoOp::Aggregate`]'s `Vec<Document>`) so the
/// parser doesn't need to depend on driver option types.
#[derive(Debug, Clone, PartialEq)]
pub enum UpdateSpec {
    Document(Document),
    Pipeline(Vec<Document>),
}

impl From<UpdateSpec> for mongodb::options::UpdateModifications {
    fn from(spec: UpdateSpec) -> Self {
        match spec {
            UpdateSpec::Document(d) => Self::Document(d),
            UpdateSpec::Pipeline(p) => Self::Pipeline(p),
        }
    }
}

/// Parse a *standalone* relaxed-JSON / BSON value — a document, an array, or a
/// scalar — with no surrounding `db.coll.method(…)` call.
///
/// This is the aggregation editor's entry point into the same grammar the query
/// editor already speaks: a pipeline the user types as `[ { $match: { status:
/// "A" } } ]` (unquoted keys, single quotes, trailing commas, `ObjectId(…)` /
/// `ISODate(…)` constructors) is exactly an argument the parser below already
/// knows how to read. Reusing it means the two surfaces can never disagree
/// about what a typed value means — and, just as importantly, that a pipeline
/// round-trips through [`super::values::bson_to_shell_text`] without a second,
/// subtly different grammar being invented for it.
///
/// Rejects trailing input, so a half-written second value is an error rather
/// than being silently dropped.
pub fn parse_relaxed_value(input: &str) -> AppResult<Bson> {
    let mut p = Parser::new(input);
    let value = p.parse_value()?;
    p.skip_ws();
    if p.pos < p.src.len() {
        return Err(AppError::InvalidInput(format!(
            "unexpected trailing input at position {} (expected a single value)",
            p.pos
        )));
    }
    Ok(value)
}

/// Skip leading whitespace and comments, in both forms this grammar accepts.
///
/// Shared by [`looks_like_mongo`] and [`parse`] so the two cannot disagree
/// about where a statement begins — the pair of them is an authorisation
/// decision (`db::classify`), and a prefix check that says "not Mongo" for a
/// statement the parser would happily run is exactly the shape of a hole.
///
/// It exists because neither skipped comments at all. A buffer opening with a
/// `// note` was rejected with "MongoDB statements must start with `db.`",
/// which a new query tab hit on its very first run: it used to seed itself
/// with a `//` hint, so the line explaining what the tab ran was the line
/// stopping it from running. Hand-written notes are the general case, and
/// `Ctrl+/` in that tab inserts exactly this.
///
/// Trailing trivia needs no equivalent: [`finish`] skips comments and a `;`
/// after the statement, and refuses anything else rather than ignoring it.
fn strip_leading_trivia(sql: &str) -> &str {
    let mut rest = sql.trim_start();
    loop {
        let tail = if let Some(after) = rest.strip_prefix("//") {
            // An unterminated line comment runs to the end of the input.
            match after.find('\n') {
                Some(i) => &after[i + 1..],
                None => "",
            }
        } else if let Some(after) = rest.strip_prefix("/*") {
            // An unterminated block comment swallows the rest, which then
            // fails the `db.` check below — the same answer the user would
            // get from the server, and never a half-read statement.
            match after.find("*/") {
                Some(i) => &after[i + 2..],
                None => "",
            }
        } else {
            return rest;
        };
        rest = tail.trim_start();
    }
}

/// Whether `sql` is addressed to the mongosh grammar rather than to a SQL
/// dialect.
///
/// The same `db.` prefix [`parse`] insists on below, exposed so a caller can
/// pick a classifier without owning the pool. That matters: the MCP
/// connector's own connection map is empty whenever the desktop app is serving
/// the shared pool, so deriving "is this a Mongo statement?" from the *pool*
/// silently answered "no" for every bridged call. The statement text is the one
/// thing both sides always have.
pub fn looks_like_mongo(sql: &str) -> bool {
    strip_leading_trivia(sql).starts_with("db.")
}

/// Parse one `mongosh`-style statement.
pub fn parse(input: &str) -> AppResult<ParsedCommand> {
    let src = strip_leading_trivia(input)
        .trim_end()
        .trim_end_matches(';')
        .trim_end();
    if !src.starts_with("db.") {
        return Err(AppError::InvalidInput(
            "MongoDB statements must start with `db.` (e.g. db.users.find({}))".into(),
        ));
    }
    let rest = &src[3..];

    // Collection: either getCollection("name") or a dotted identifier up to the
    // first method call `(`. We split at the last `.` that precedes the first
    // `(` so `db.my.coll.find(` → collection `my.coll`, method `find`.
    let paren = rest
        .find('(')
        .ok_or_else(|| AppError::InvalidInput("expected a method call, e.g. .find({})".into()))?;
    let head = &rest[..paren]; // e.g. "users.find" or "getCollection(\"x\").find" won't reach here

    let (collection, method) = if let Some(stripped) = rest.strip_prefix("getCollection(") {
        // db.getCollection("name").method(...)
        let mut p = Parser::new(stripped);
        let name = p.parse_string_literal()?;
        p.skip_ws();
        p.expect(')')?;
        p.skip_ws();
        p.expect('.')?;
        let method = p.parse_ident();
        p.skip_ws();
        p.expect('(')?;
        let args_and_tail = &stripped[p.pos..];
        return finish(name, &method, args_and_tail);
    } else {
        let dot = head
            .rfind('.')
            .ok_or_else(|| AppError::InvalidInput("expected db.<collection>.<method>(…)".into()))?;
        (head[..dot].to_string(), head[dot + 1..].to_string())
    };

    if collection.is_empty() {
        return Err(AppError::InvalidInput("missing collection name".into()));
    }
    finish(collection, &method, &rest[paren + 1..])
}

/// Parse the argument list (starting just after the opening `(` of the primary
/// method) plus any chained cursor modifiers, into a [`ParsedCommand`].
fn finish(collection: String, method: &str, args_and_tail: &str) -> AppResult<ParsedCommand> {
    let mut p = Parser::new(args_and_tail);
    let args = p.parse_arg_list()?; // consumes through the matching ')'

    // Collect chained modifiers: .sort(...) .limit(n) .skip(n) .projection(...)
    // .collation(...) .hint(...)
    let mut mods = CursorModifiers::default();
    loop {
        p.skip_ws();
        if !p.eat('.') {
            break;
        }
        let m = p.parse_ident();
        p.skip_ws();
        p.expect('(')?;
        let margs = p.parse_arg_list()?;
        match m.as_str() {
            "sort" => mods.sort = Some(first_doc(&margs, "sort")?),
            "limit" => mods.limit = Some(first_int(&margs, "limit")?),
            "skip" => mods.skip = Some(first_int(&margs, "skip")?),
            "projection" | "project" => mods.projection = Some(first_doc(&margs, "projection")?),
            "collation" => mods.collation = Some(first_doc(&margs, "collation")?),
            "hint" => {
                mods.hint = Some(match margs.first() {
                    Some(b @ (Bson::String(_) | Bson::Document(_))) => b.clone(),
                    _ => {
                        return Err(AppError::InvalidInput(
                            "hint() expects an index name or a key document".into(),
                        ))
                    }
                })
            }
            other => {
                return Err(AppError::InvalidInput(format!(
                    "unsupported cursor modifier `.{other}()` (allowed: sort, limit, skip, \
                     projection, collation, hint)"
                )))
            }
        }
    }

    // Nothing may follow the statement but trivia and a `;`. The loop above
    // stops at the first thing that is not a `.modifier(`, and what used to
    // come next was simply never read: `db.a.count({})` followed by
    // `db.b.count({})` ran the first and reported success, with no sign that
    // the second had been dropped. Callers that run several statements split
    // them first (`execute_batch`), so a leftover here is one that was meant to
    // run and would not have.
    p.skip_ws();
    p.eat(';');
    p.skip_ws();
    if p.peek().is_some() {
        let tail: String = p.chars[p.pos..].chars().take(40).collect();
        return Err(AppError::InvalidInput(format!(
            "unexpected text after the statement: `{}` — separate statements with `;` or a \
             line break and run them as a batch",
            tail.trim_end()
        )));
    }

    let op = build_op(method, args, mods)?;
    Ok(ParsedCommand { collection, op })
}

/// The chained cursor modifiers of a statement, collected before the method
/// they apply to is known. Only `find`/`findOne` reads them.
#[derive(Default)]
struct CursorModifiers {
    projection: Option<Document>,
    sort: Option<Document>,
    limit: Option<i64>,
    skip: Option<i64>,
    collation: Option<Document>,
    hint: Option<Bson>,
}

/// Assemble a [`MongoOp`] from the method name and its parsed arguments.
fn build_op(method: &str, mut args: Vec<Bson>, mods: CursorModifiers) -> AppResult<MongoOp> {
    let CursorModifiers {
        projection,
        sort,
        limit,
        skip,
        collation,
        hint,
    } = mods;
    let take_doc = |args: &mut Vec<Bson>, idx: usize, what: &str| -> AppResult<Document> {
        match args.get(idx) {
            Some(Bson::Document(d)) => Ok(d.clone()),
            Some(_) => Err(AppError::InvalidInput(format!(
                "{what}: argument {} must be a document",
                idx + 1
            ))),
            None => Ok(Document::new()),
        }
    };

    // The `update` argument of updateOne/updateMany: a document
    // (`{$set: {...}}`) or, since MongoDB 4.2, an aggregation pipeline
    // (`[{$set: {...}}, …]`) — see `UpdateSpec`.
    let take_update_spec = |args: &mut Vec<Bson>, what: &str| -> AppResult<UpdateSpec> {
        match args.get(1) {
            Some(Bson::Document(d)) => Ok(UpdateSpec::Document(d.clone())),
            Some(Bson::Array(items)) => items
                .iter()
                .map(|b| match b {
                    Bson::Document(d) => Ok(d.clone()),
                    _ => Err(AppError::InvalidInput(format!(
                        "{what}: pipeline stages must be documents"
                    ))),
                })
                .collect::<AppResult<Vec<_>>>()
                .map(UpdateSpec::Pipeline),
            Some(_) => Err(AppError::InvalidInput(format!(
                "{what}: argument 2 must be a document or an aggregation pipeline array"
            ))),
            None => Ok(UpdateSpec::Document(Document::new())),
        }
    };

    match method {
        "find" | "findOne" => {
            let filter = take_doc(&mut args, 0, method)?;
            // A second positional argument is the projection.
            let inline_proj = match args.get(1) {
                Some(Bson::Document(d)) => Some(d.clone()),
                _ => None,
            };
            Ok(MongoOp::Find {
                filter,
                projection: projection.or(inline_proj),
                sort,
                limit,
                skip,
                collation: collation.map(Box::new),
                hint: hint.map(Box::new),
                one: method == "findOne",
            })
        }
        "aggregate" => {
            let pipeline = match args.into_iter().next() {
                Some(Bson::Array(items)) => items
                    .into_iter()
                    .map(|b| match b {
                        Bson::Document(d) => Ok(d),
                        _ => Err(AppError::InvalidInput(
                            "aggregate: pipeline stages must be documents".into(),
                        )),
                    })
                    .collect::<AppResult<Vec<_>>>()?,
                _ => {
                    return Err(AppError::InvalidInput(
                        "aggregate expects a pipeline array: aggregate([{…}, …])".into(),
                    ))
                }
            };
            Ok(MongoOp::Aggregate { pipeline })
        }
        "countDocuments" | "count" => Ok(MongoOp::Count {
            filter: take_doc(&mut args, 0, method)?,
        }),
        "distinct" => {
            let field = match args.first() {
                Some(Bson::String(s)) => s.clone(),
                _ => {
                    return Err(AppError::InvalidInput(
                        "distinct expects a field name string: distinct(\"field\")".into(),
                    ))
                }
            };
            let filter = take_doc(&mut args, 1, "distinct")?;
            Ok(MongoOp::Distinct { field, filter })
        }
        "insertOne" => Ok(MongoOp::InsertOne {
            doc: take_doc(&mut args, 0, "insertOne")?,
        }),
        "insertMany" => {
            let docs = match args.into_iter().next() {
                Some(Bson::Array(items)) => items
                    .into_iter()
                    .map(|b| match b {
                        Bson::Document(d) => Ok(d),
                        _ => Err(AppError::InvalidInput(
                            "insertMany: every element must be a document".into(),
                        )),
                    })
                    .collect::<AppResult<Vec<_>>>()?,
                _ => {
                    return Err(AppError::InvalidInput(
                        "insertMany expects an array: insertMany([{…}, …])".into(),
                    ))
                }
            };
            Ok(MongoOp::InsertMany { docs })
        }
        "updateOne" | "updateMany" => {
            let filter = take_doc(&mut args, 0, method)?;
            let update = take_update_spec(&mut args, method)?;
            if method == "updateOne" {
                Ok(MongoOp::UpdateOne { filter, update })
            } else {
                Ok(MongoOp::UpdateMany { filter, update })
            }
        }
        "replaceOne" => {
            let filter = take_doc(&mut args, 0, "replaceOne")?;
            let replacement = take_doc(&mut args, 1, "replaceOne")?;
            Ok(MongoOp::ReplaceOne {
                filter,
                replacement,
            })
        }
        "deleteOne" => Ok(MongoOp::DeleteOne {
            filter: take_doc(&mut args, 0, "deleteOne")?,
        }),
        "deleteMany" => Ok(MongoOp::DeleteMany {
            filter: take_doc(&mut args, 0, "deleteMany")?,
        }),
        "createIndex" => {
            let keys = match args.first() {
                Some(Bson::Document(d)) => d.clone(),
                _ => {
                    return Err(AppError::InvalidInput(
                        "createIndex expects a keys document: createIndex({field: 1})".into(),
                    ))
                }
            };
            Ok(MongoOp::CreateIndex {
                keys,
                options: take_doc(&mut args, 1, "createIndex")?,
            })
        }
        "dropIndex" => Ok(MongoOp::DropIndex {
            name: take_name(&args, "dropIndex")?,
        }),
        "hideIndex" | "unhideIndex" => Ok(MongoOp::SetIndexHidden {
            name: take_name(&args, method)?,
            hidden: method == "hideIndex",
        }),
        "drop" => Ok(MongoOp::DropCollection),
        "renameCollection" => {
            let to = take_name(&args, "renameCollection")?;
            // `dropTarget: true` would let a rename delete whatever already
            // holds the destination name. `schema::rename_collection` pins it
            // to `false` so that collision is an error; accepting the flag here
            // would make the grammar the one way round that guarantee.
            if matches!(args.get(1), Some(Bson::Boolean(true))) {
                return Err(AppError::InvalidInput(
                    "renameCollection: `dropTarget: true` is not supported — it would delete \
                     whatever already holds the destination name. Drop it explicitly first."
                        .into(),
                ));
            }
            Ok(MongoOp::RenameCollection { to })
        }
        other => Err(AppError::InvalidInput(format!(
            "unsupported MongoDB method `{other}` (supported: find, findOne, aggregate, \
             countDocuments, distinct, insertOne, insertMany, updateOne, updateMany, \
             replaceOne, deleteOne, deleteMany, createIndex, dropIndex, hideIndex, \
             unhideIndex, drop, renameCollection)"
        ))),
    }
}

/// The first argument as a non-empty string — an index name, or a rename
/// destination.
fn take_name(args: &[Bson], what: &str) -> AppResult<String> {
    match args.first() {
        Some(Bson::String(s)) if !s.trim().is_empty() => Ok(s.trim().to_string()),
        _ => Err(AppError::InvalidInput(format!(
            "{what} expects a name string: {what}(\"name\")"
        ))),
    }
}

fn first_doc(args: &[Bson], what: &str) -> AppResult<Document> {
    match args.first() {
        Some(Bson::Document(d)) => Ok(d.clone()),
        _ => Err(AppError::InvalidInput(format!(
            "{what}() expects a document argument"
        ))),
    }
}

fn first_int(args: &[Bson], what: &str) -> AppResult<i64> {
    match args.first() {
        Some(Bson::Int32(i)) => Ok(*i as i64),
        Some(Bson::Int64(i)) => Ok(*i),
        Some(Bson::Double(f)) => Ok(*f as i64),
        _ => Err(AppError::InvalidInput(format!(
            "{what}() expects an integer argument"
        ))),
    }
}

// ---------------------------------------------------------------------------
// Relaxed-JSON value parser
// ---------------------------------------------------------------------------

/// A small recursive-descent parser over the relaxed-JSON / BSON-constructor
/// grammar used inside argument lists. Tracks a byte position into `src`.
struct Parser<'a> {
    src: &'a [u8],
    chars: &'a str,
    pos: usize,
}

impl<'a> Parser<'a> {
    fn new(s: &'a str) -> Self {
        Parser {
            src: s.as_bytes(),
            chars: s,
            pos: 0,
        }
    }

    /// Skip whitespace *and* JS-style comments (`// …` to end of line, `/* … */`).
    ///
    /// Comments matter for the aggregation editor, where a stage body is a
    /// document a user reads and annotates like code rather than a one-line
    /// filter typed into the query bar; MongoDB Compass accepts them in the
    /// same position. They are skipped here rather than in a pre-pass so a `//`
    /// inside a string literal is untouched — string literals are consumed by
    /// `parse_string_literal`, which never calls back into this.
    fn skip_ws(&mut self) {
        while self.pos < self.src.len() {
            let c = self.src[self.pos];
            if c == b' ' || c == b'\t' || c == b'\n' || c == b'\r' {
                self.pos += 1;
            } else if c == b'/' && self.src.get(self.pos + 1) == Some(&b'/') {
                self.pos += 2;
                while self.pos < self.src.len() && self.src[self.pos] != b'\n' {
                    self.pos += 1;
                }
            } else if c == b'/' && self.src.get(self.pos + 1) == Some(&b'*') {
                self.pos += 2;
                while self.pos < self.src.len() {
                    if self.src[self.pos] == b'*' && self.src.get(self.pos + 1) == Some(&b'/') {
                        self.pos += 2;
                        break;
                    }
                    self.pos += 1;
                }
            } else {
                break;
            }
        }
    }

    fn peek(&self) -> Option<u8> {
        self.src.get(self.pos).copied()
    }

    fn eat(&mut self, c: char) -> bool {
        self.skip_ws();
        if self.peek() == Some(c as u8) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn expect(&mut self, c: char) -> AppResult<()> {
        if self.eat(c) {
            Ok(())
        } else {
            Err(AppError::InvalidInput(format!(
                "expected `{c}` at position {} in MongoDB statement",
                self.pos
            )))
        }
    }

    /// Read an identifier ([A-Za-z0-9_$]).
    fn parse_ident(&mut self) -> String {
        self.skip_ws();
        let start = self.pos;
        while self.pos < self.src.len() {
            let c = self.src[self.pos];
            if c.is_ascii_alphanumeric() || c == b'_' || c == b'$' {
                self.pos += 1;
            } else {
                break;
            }
        }
        self.chars[start..self.pos].to_string()
    }

    /// Parse a comma-separated argument list, consuming through the matching
    /// closing `)`. Assumes the opening `(` has already been consumed.
    fn parse_arg_list(&mut self) -> AppResult<Vec<Bson>> {
        let mut out = Vec::new();
        self.skip_ws();
        if self.eat(')') {
            return Ok(out);
        }
        loop {
            let v = self.parse_value()?;
            out.push(v);
            self.skip_ws();
            if self.eat(',') {
                self.skip_ws();
                // Allow a trailing comma before the close paren.
                if self.peek() == Some(b')') {
                    self.pos += 1;
                    break;
                }
                continue;
            }
            self.expect(')')?;
            break;
        }
        Ok(out)
    }

    /// Parse a single relaxed-JSON / BSON value.
    fn parse_value(&mut self) -> AppResult<Bson> {
        self.skip_ws();
        match self.peek() {
            Some(b'{') => self.parse_object(),
            Some(b'[') => self.parse_array(),
            Some(b'"') | Some(b'\'') => Ok(Bson::String(self.parse_string_literal()?)),
            Some(c) if c == b'-' || c.is_ascii_digit() => self.parse_number(),
            Some(c) if c.is_ascii_alphabetic() || c == b'_' || c == b'$' => {
                self.parse_keyword_or_ctor()
            }
            other => Err(AppError::InvalidInput(format!(
                "unexpected character {:?} in MongoDB statement at position {}",
                other.map(|b| b as char),
                self.pos
            ))),
        }
    }

    fn parse_object(&mut self) -> AppResult<Bson> {
        self.expect('{')?;
        let mut doc = Document::new();
        self.skip_ws();
        if self.eat('}') {
            return Ok(Bson::Document(doc));
        }
        loop {
            self.skip_ws();
            // Key: quoted string or bare identifier.
            let key = match self.peek() {
                Some(b'"') | Some(b'\'') => self.parse_string_literal()?,
                _ => {
                    let id = self.parse_ident();
                    if id.is_empty() {
                        return Err(AppError::InvalidInput(
                            "expected an object key in MongoDB statement".into(),
                        ));
                    }
                    id
                }
            };
            self.skip_ws();
            self.expect(':')?;
            let value = self.parse_value()?;
            doc.insert(key, value);
            self.skip_ws();
            if self.eat(',') {
                self.skip_ws();
                if self.peek() == Some(b'}') {
                    self.pos += 1; // trailing comma
                    break;
                }
                continue;
            }
            self.expect('}')?;
            break;
        }
        // Typed values are produced by the constructor grammar (ObjectId(...),
        // ISODate(...), Number*(...)), so a plain object is returned as-is.
        // Literal Extended JSON wrappers (`{$oid: …}`) are uncommon in hand-typed
        // queries — use the constructors instead.
        Ok(Bson::Document(doc))
    }

    fn parse_array(&mut self) -> AppResult<Bson> {
        self.expect('[')?;
        let mut out = Vec::new();
        self.skip_ws();
        if self.eat(']') {
            return Ok(Bson::Array(out));
        }
        loop {
            let v = self.parse_value()?;
            out.push(v);
            self.skip_ws();
            if self.eat(',') {
                self.skip_ws();
                if self.peek() == Some(b']') {
                    self.pos += 1;
                    break;
                }
                continue;
            }
            self.expect(']')?;
            break;
        }
        Ok(Bson::Array(out))
    }

    /// Parse a `"…"` or `'…'` string literal with basic escape handling.
    fn parse_string_literal(&mut self) -> AppResult<String> {
        self.skip_ws();
        let quote = match self.peek() {
            Some(q @ b'"') | Some(q @ b'\'') => q,
            _ => {
                return Err(AppError::InvalidInput(
                    "expected a string literal in MongoDB statement".into(),
                ))
            }
        };
        self.pos += 1;
        let mut s = String::new();
        while self.pos < self.src.len() {
            let c = self.src[self.pos];
            if c == b'\\' {
                self.pos += 1;
                if let Some(esc) = self.src.get(self.pos) {
                    match esc {
                        b'n' => s.push('\n'),
                        b't' => s.push('\t'),
                        b'r' => s.push('\r'),
                        b'\\' => s.push('\\'),
                        b'"' => s.push('"'),
                        b'\'' => s.push('\''),
                        b'/' => s.push('/'),
                        other => s.push(*other as char),
                    }
                    self.pos += 1;
                }
            } else if c == quote {
                self.pos += 1;
                return Ok(s);
            } else {
                // Copy a full UTF-8 char.
                let ch_len = utf8_len(c);
                let end = (self.pos + ch_len).min(self.src.len());
                s.push_str(&self.chars[self.pos..end]);
                self.pos = end;
            }
        }
        Err(AppError::InvalidInput(
            "unterminated string literal in MongoDB statement".into(),
        ))
    }

    fn parse_number(&mut self) -> AppResult<Bson> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        let mut is_float = false;
        while self.pos < self.src.len() {
            let c = self.src[self.pos];
            if c.is_ascii_digit() {
                self.pos += 1;
            } else if c == b'.' || c == b'e' || c == b'E' || c == b'+' || c == b'-' {
                is_float = true;
                self.pos += 1;
            } else {
                break;
            }
        }
        let text = &self.chars[start..self.pos];
        if is_float {
            text.parse::<f64>()
                .map(Bson::Double)
                .map_err(|_| AppError::InvalidInput(format!("invalid number `{text}`")))
        } else if let Ok(i) = text.parse::<i32>() {
            Ok(Bson::Int32(i))
        } else if let Ok(i) = text.parse::<i64>() {
            Ok(Bson::Int64(i))
        } else {
            text.parse::<f64>()
                .map(Bson::Double)
                .map_err(|_| AppError::InvalidInput(format!("invalid number `{text}`")))
        }
    }

    /// Parse a bare keyword (`true`/`false`/`null`) or a BSON constructor call
    /// (`ObjectId(...)`, `ISODate(...)`, `new Date(...)`, `NumberLong(...)`, …).
    fn parse_keyword_or_ctor(&mut self) -> AppResult<Bson> {
        // Support the `new` prefix used by `new Date(...)`.
        let mut ident = self.parse_ident();
        if ident == "new" {
            self.skip_ws();
            ident = self.parse_ident();
        }
        self.skip_ws();
        // Plain keyword (no call parens).
        if self.peek() != Some(b'(') {
            return match ident.as_str() {
                "true" => Ok(Bson::Boolean(true)),
                "false" => Ok(Bson::Boolean(false)),
                "null" | "undefined" => Ok(Bson::Null),
                other => Err(AppError::InvalidInput(format!(
                    "unexpected token `{other}` in MongoDB statement (bare identifiers are not \
                     supported; quote strings and use ObjectId(...)/ISODate(...) for typed values)"
                ))),
            };
        }
        // Constructor call: read its single argument.
        self.expect('(')?;
        let inner = self.parse_arg_list()?;
        let first = inner.into_iter().next();
        match ident.as_str() {
            "ObjectId" => {
                let s = bson_as_string(&first)?;
                mongodb::bson::oid::ObjectId::from_str(&s)
                    .map(Bson::ObjectId)
                    .map_err(|_| AppError::InvalidInput(format!("invalid ObjectId(\"{s}\")")))
            }
            "ISODate" | "Date" => {
                let s = bson_as_string(&first)?;
                mongodb::bson::DateTime::parse_rfc3339_str(&s)
                    .map(Bson::DateTime)
                    .map_err(|_| AppError::InvalidInput(format!("invalid date `{s}`")))
            }
            "NumberLong" => num_ctor_i64(first).map(Bson::Int64),
            "NumberInt" => num_ctor_i64(first).map(|i| Bson::Int32(i as i32)),
            "NumberDecimal" => {
                let s = bson_as_string(&first)?;
                mongodb::bson::Decimal128::from_str(&s)
                    .map(Bson::Decimal128)
                    .map_err(|_| AppError::InvalidInput(format!("invalid NumberDecimal(\"{s}\")")))
            }
            // mongosh's own spelling of a standard (subtype 4) UUID, and what
            // `values::bson_to_shell_text` writes one as, so a filter on a UUID
            // `_id` reads back from the query panel's *Result* line (ADR #154).
            "UUID" => {
                let s = bson_as_string(&first)?;
                mongodb::bson::Uuid::parse_str(&s)
                    .map(Bson::from)
                    .map_err(|_| AppError::InvalidInput(format!("invalid UUID(\"{s}\")")))
            }
            "NumberDouble" => {
                let s = bson_as_string(&first)?;
                s.parse::<f64>()
                    .map(Bson::Double)
                    .map_err(|_| AppError::InvalidInput(format!("invalid NumberDouble(\"{s}\")")))
            }
            other => Err(AppError::InvalidInput(format!(
                "unsupported constructor `{other}(...)` (supported: ObjectId, ISODate/Date, \
                 NumberLong, NumberInt, NumberDecimal, NumberDouble, UUID)"
            ))),
        }
    }
}

/// Extract a string out of an optional BSON constructor argument.
fn bson_as_string(b: &Option<Bson>) -> AppResult<String> {
    match b {
        Some(Bson::String(s)) => Ok(s.clone()),
        Some(Bson::Int32(i)) => Ok(i.to_string()),
        Some(Bson::Int64(i)) => Ok(i.to_string()),
        _ => Err(AppError::InvalidInput(
            "constructor expects a string argument".into(),
        )),
    }
}

/// Coerce a constructor argument (string or number) to `i64`.
fn num_ctor_i64(b: Option<Bson>) -> AppResult<i64> {
    match b {
        Some(Bson::String(s)) => s
            .parse::<i64>()
            .map_err(|_| AppError::InvalidInput(format!("invalid integer `{s}`"))),
        Some(Bson::Int32(i)) => Ok(i as i64),
        Some(Bson::Int64(i)) => Ok(i),
        Some(Bson::Double(f)) => Ok(f as i64),
        _ => Err(AppError::InvalidInput(
            "NumberLong/NumberInt expect a numeric or string argument".into(),
        )),
    }
}

/// Length in bytes of a UTF-8 character given its lead byte.
fn utf8_len(lead: u8) -> usize {
    if lead < 0x80 {
        1
    } else if lead >> 5 == 0b110 {
        2
    } else if lead >> 4 == 0b1110 {
        3
    } else {
        4
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mongodb::bson::doc;

    #[test]
    fn parses_a_standalone_relaxed_value() {
        let v = parse_relaxed_value("{ $match: { status: 'A', n: { $gt: 3 } } }").unwrap();
        assert_eq!(
            v,
            Bson::Document(doc! {"$match": {"status": "A", "n": {"$gt": 3}}})
        );
    }

    #[test]
    fn standalone_parse_rejects_trailing_input() {
        // Two values back to back is a mistake worth reporting, not a reason to
        // silently keep the first one.
        assert!(parse_relaxed_value("{a: 1} {b: 2}").is_err());
    }

    #[test]
    fn comments_are_skipped_outside_string_literals() {
        let v = parse_relaxed_value(
            r#"{
              // keep the active ones
              status: "A", /* inline */ n: 1,
              note: "not // a comment"
            }"#,
        )
        .unwrap();
        assert_eq!(
            v,
            Bson::Document(doc! {"status": "A", "n": 1, "note": "not // a comment"})
        );
    }

    #[test]
    fn parses_find_with_filter() {
        let cmd = parse("db.users.find({age: {$gt: 21}})").unwrap();
        assert_eq!(cmd.collection, "users");
        match cmd.op {
            MongoOp::Find { filter, one, .. } => {
                assert!(!one);
                assert_eq!(filter, doc! {"age": {"$gt": 21}});
            }
            other => panic!("expected Find, got {other:?}"),
        }
    }

    #[test]
    fn parses_collation_and_hint_modifiers() {
        let cmd = parse(
            "db.users.find({ name: 'ana' }).collation({ locale: 'es', strength: 1 }).hint({ name: 1 })",
        )
        .unwrap();
        match cmd.op {
            MongoOp::Find {
                collation, hint, ..
            } => {
                assert_eq!(
                    collation.as_deref(),
                    Some(&doc! { "locale": "es", "strength": 1 })
                );
                assert_eq!(hint.as_deref(), Some(&Bson::Document(doc! { "name": 1 })));
            }
            other => panic!("expected Find, got {other:?}"),
        }
        assert!(parse("db.users.find().hint(3)").is_err());
    }

    #[test]
    fn parses_chained_cursor_modifiers() {
        let cmd = parse("db.users.find().sort({age: -1}).limit(10).skip(5)").unwrap();
        match cmd.op {
            MongoOp::Find {
                sort, limit, skip, ..
            } => {
                assert_eq!(sort, Some(doc! {"age": -1}));
                assert_eq!(limit, Some(10));
                assert_eq!(skip, Some(5));
            }
            other => panic!("expected Find, got {other:?}"),
        }
    }

    #[test]
    fn parses_objectid_constructor() {
        let cmd = parse("db.users.findOne({_id: ObjectId(\"507f1f77bcf86cd799439011\")})").unwrap();
        match cmd.op {
            MongoOp::Find { filter, one, .. } => {
                assert!(one);
                assert!(matches!(filter.get("_id"), Some(Bson::ObjectId(_))));
            }
            other => panic!("expected Find, got {other:?}"),
        }
    }

    #[test]
    fn parses_aggregate_pipeline() {
        let cmd = parse("db.orders.aggregate([{$match: {status: 'A'}}, {$group: {_id: '$cust'}}])")
            .unwrap();
        match cmd.op {
            MongoOp::Aggregate { pipeline } => assert_eq!(pipeline.len(), 2),
            other => panic!("expected Aggregate, got {other:?}"),
        }
    }

    #[test]
    fn parses_update_one_with_two_docs() {
        let cmd = parse("db.users.updateOne({_id: 1}, {$set: {name: 'y'}})").unwrap();
        match cmd.op {
            MongoOp::UpdateOne { filter, update } => {
                assert_eq!(filter, doc! {"_id": 1});
                assert_eq!(update, UpdateSpec::Document(doc! {"$set": {"name": "y"}}));
            }
            other => panic!("expected UpdateOne, got {other:?}"),
        }
    }

    #[test]
    fn parses_update_many_with_aggregation_pipeline() {
        let cmd =
            parse("db.users.updateMany({active: true}, [{$set: {name: {$toUpper: '$name'}}}])")
                .unwrap();
        match cmd.op {
            MongoOp::UpdateMany { filter, update } => {
                assert_eq!(filter, doc! {"active": true});
                assert_eq!(
                    update,
                    UpdateSpec::Pipeline(vec![doc! {"$set": {"name": {"$toUpper": "$name"}}}])
                );
            }
            other => panic!("expected UpdateMany, got {other:?}"),
        }
    }

    #[test]
    fn dotted_collection_name() {
        let cmd = parse("db.my.coll.find({})").unwrap();
        assert_eq!(cmd.collection, "my.coll");
    }

    #[test]
    fn single_quotes_and_trailing_commas() {
        let cmd = parse("db.t.find({a: 'x', b: 1,})").unwrap();
        match cmd.op {
            MongoOp::Find { filter, .. } => {
                assert_eq!(filter, doc! {"a": "x", "b": 1});
            }
            other => panic!("expected Find, got {other:?}"),
        }
    }

    #[test]
    fn rejects_unknown_method() {
        assert!(parse("db.t.frobnicate({})").is_err());
    }

    #[test]
    fn rejects_non_db_prefix() {
        assert!(parse("show collections").is_err());
    }

    #[test]
    fn get_collection_form() {
        let cmd = parse("db.getCollection(\"weird name\").find({})").unwrap();
        assert_eq!(cmd.collection, "weird name");
    }

    #[test]
    fn parses_create_index_with_and_without_options() {
        let cmd = parse("db.users.createIndex({createdAt: -1})").unwrap();
        assert_eq!(cmd.collection, "users");
        assert_eq!(
            cmd.op,
            MongoOp::CreateIndex {
                keys: doc! {"createdAt": -1},
                options: Document::new(),
            }
        );

        let cmd = parse("db.users.createIndex({email: 1}, {unique: true})").unwrap();
        assert_eq!(
            cmd.op,
            MongoOp::CreateIndex {
                keys: doc! {"email": 1},
                options: doc! {"unique": true},
            }
        );
    }

    /// The direction is the whole point of carrying a parsed key document
    /// rather than a field list: rebuilding `{createdAt: -1}` from
    /// `["createdAt"]` recreates it ascending.
    #[test]
    fn create_index_keeps_the_key_direction() {
        let cmd = parse("db.users.createIndex({a: 1, b: -1, c: \"text\"})").unwrap();
        match cmd.op {
            MongoOp::CreateIndex { keys, .. } => {
                assert_eq!(keys, doc! {"a": 1, "b": -1, "c": "text"});
                assert_eq!(keys.keys().collect::<Vec<_>>(), vec!["a", "b", "c"]);
            }
            other => panic!("expected CreateIndex, got {other:?}"),
        }
    }

    #[test]
    fn create_index_needs_a_keys_document() {
        assert!(parse("db.users.createIndex()").is_err());
        assert!(parse("db.users.createIndex(\"a\")").is_err());
    }

    #[test]
    fn parses_drop_index_and_hide_index() {
        assert_eq!(
            parse("db.users.dropIndex(\"email_1\")").unwrap().op,
            MongoOp::DropIndex {
                name: "email_1".into()
            }
        );
        assert_eq!(
            parse("db.users.hideIndex(\"email_1\")").unwrap().op,
            MongoOp::SetIndexHidden {
                name: "email_1".into(),
                hidden: true,
            }
        );
        assert_eq!(
            parse("db.users.unhideIndex(\"email_1\")").unwrap().op,
            MongoOp::SetIndexHidden {
                name: "email_1".into(),
                hidden: false,
            }
        );
        // A name is required and must not be blank — an empty string would
        // reach `dropIndexes` as a name the server cannot match.
        assert!(parse("db.users.dropIndex()").is_err());
        assert!(parse("db.users.dropIndex(\"  \")").is_err());
    }

    #[test]
    fn parses_drop_and_rename() {
        assert_eq!(
            parse("db.users.drop()").unwrap().op,
            MongoOp::DropCollection
        );
        assert_eq!(
            parse("db.users.renameCollection(\"clients\")").unwrap().op,
            MongoOp::RenameCollection {
                to: "clients".into()
            }
        );
        // A dotted name is a *collection* name, never a database qualifier —
        // see `MongoOp::RenameCollection`. It reaches `rename_collection`
        // whole, so the rename stays inside the current database.
        assert_eq!(
            parse("db.users.renameCollection(\"logs.2024\")")
                .unwrap()
                .op,
            MongoOp::RenameCollection {
                to: "logs.2024".into()
            }
        );
    }

    /// `dropTarget: true` would let a rename delete whatever already holds the
    /// destination name; `schema::rename_collection` pins it to `false`, and the
    /// grammar must not be a way round that.
    #[test]
    fn rename_refuses_drop_target() {
        assert!(parse("db.users.renameCollection(\"clients\", true)").is_err());
        assert!(parse("db.users.renameCollection(\"clients\", false)").is_ok());
    }

    #[test]
    fn class_puts_every_operation_in_one_tier() {
        use crate::db::sql::StmtClass;

        for sql in [
            "db.t.find({})",
            "db.t.findOne({})",
            "db.t.aggregate([])",
            "db.t.countDocuments({})",
            "db.t.distinct(\"f\")",
        ] {
            assert_eq!(parse(sql).unwrap().op.class(), StmtClass::Read, "{sql}");
            assert!(parse(sql).unwrap().op.is_read(), "{sql}");
        }

        for sql in [
            "db.t.insertOne({})",
            "db.t.insertMany([{a: 1}])",
            "db.t.updateOne({}, {$set: {a: 1}})",
            "db.t.updateMany({}, {$set: {a: 1}})",
            "db.t.replaceOne({}, {})",
            "db.t.deleteOne({})",
            "db.t.deleteMany({})",
        ] {
            assert_eq!(
                parse(sql).unwrap().op.class(),
                StmtClass::DataWrite,
                "{sql}"
            );
            assert!(!parse(sql).unwrap().op.is_read(), "{sql}");
        }

        for sql in [
            "db.t.createIndex({a: 1})",
            "db.t.dropIndex(\"a_1\")",
            "db.t.hideIndex(\"a_1\")",
            "db.t.drop()",
            "db.t.renameCollection(\"u\")",
        ] {
            assert_eq!(parse(sql).unwrap().op.class(), StmtClass::Ddl, "{sql}");
            assert!(!parse(sql).unwrap().op.is_read(), "{sql}");
        }
    }

    #[test]
    fn every_operation_names_its_own_verb() {
        use crate::db::sql::Verbs;

        for (sql, expected) in [
            ("db.t.find({})", Verbs::SELECT),
            ("db.t.aggregate([{$match: {a: 1}}])", Verbs::SELECT),
            ("db.t.insertOne({a: 1})", Verbs::INSERT),
            ("db.t.insertMany([{a: 1}])", Verbs::INSERT),
            ("db.t.updateOne({_id: 1}, {$set: {a: 1}})", Verbs::UPDATE),
            ("db.t.updateMany({a: 1}, {$set: {b: 1}})", Verbs::UPDATE),
            ("db.t.replaceOne({_id: 1}, {a: 2})", Verbs::UPDATE),
            ("db.t.deleteOne({_id: 1})", Verbs::DELETE),
            ("db.t.deleteMany({a: 1})", Verbs::DELETE),
            (
                "db.t.aggregate([{$merge: {into: \"u\"}}])",
                Verbs::INSERT | Verbs::UPDATE,
            ),
            ("db.t.aggregate([{$out: \"u\"}])", Verbs::DDL),
            ("db.t.createIndex({a: 1})", Verbs::DDL),
            ("db.t.drop()", Verbs::DDL),
        ] {
            let op = parse(sql).unwrap().op;
            assert_eq!(op.verbs(), expected, "{sql}");
            assert_eq!(op.class(), expected.class(), "{sql}");
        }
    }

    #[test]
    fn an_aggregation_that_writes_is_not_a_read() {
        use crate::db::sql::StmtClass;

        // `$out` creates or replaces a whole collection.
        for sql in [
            "db.t.aggregate([{$out: \"u\"}])",
            "db.t.aggregate([{$match: {a: 1}}, {$out: \"t\"}])",
        ] {
            assert_eq!(parse(sql).unwrap().op.class(), StmtClass::Ddl, "{sql}");
        }
        // `$merge` writes documents into one.
        assert_eq!(
            parse("db.t.aggregate([{$match: {}}, {$merge: {into: \"u\"}}])")
                .unwrap()
                .op
                .class(),
            StmtClass::DataWrite
        );
        // A pipeline that only reads stays a read.
        assert_eq!(
            parse("db.t.aggregate([{$match: {a: 1}}, {$group: {_id: \"$b\"}}])")
                .unwrap()
                .op
                .class(),
            StmtClass::Read
        );
    }

    #[test]
    fn unfiltered_write_is_the_empty_filter_only() {
        assert!(parse("db.t.deleteMany({})")
            .unwrap()
            .op
            .is_unfiltered_write());
        assert!(parse("db.t.deleteMany()").unwrap().op.is_unfiltered_write());
        assert!(parse("db.t.updateMany({}, {$set: {a: 1}})")
            .unwrap()
            .op
            .is_unfiltered_write());

        assert!(!parse("db.t.deleteMany({a: 1})")
            .unwrap()
            .op
            .is_unfiltered_write());
        assert!(!parse("db.t.deleteOne({})")
            .unwrap()
            .op
            .is_unfiltered_write());
        assert!(!parse("db.t.drop()").unwrap().op.is_unfiltered_write());
    }

    #[test]
    fn looks_like_mongo_matches_what_parse_accepts() {
        for sql in [
            "db.t.find({})",
            "  db.t.find({})",
            "db.getCollection(\"t\").find({})",
            "// a note
db.t.find({})",
            "/* a note */ db.t.find({})",
        ] {
            assert!(looks_like_mongo(sql), "{sql}");
            assert!(parse(sql).is_ok(), "{sql}");
        }
        for sql in ["SELECT * FROM db.t", "select 1", "  DROP TABLE t"] {
            assert!(!looks_like_mongo(sql), "{sql}");
            assert!(parse(sql).is_err(), "{sql}");
        }
    }

    /// Leading comments are skipped by both the prefix check and the parser.
    ///
    /// They were skipped by neither, which a new MongoDB query tab used to hit
    /// on its first run: it seeded itself with a `//` hint, and that line made
    /// the buffer fail the `db.` check. The seed is gone, but a hand-written
    /// note is the general case — `Ctrl+/` in that tab writes exactly this.
    mod leading_comments {
        use super::*;

        fn collection_of(sql: &str) -> String {
            parse(sql).unwrap().collection
        }

        #[test]
        fn a_line_comment_above_the_statement_is_skipped() {
            assert_eq!(
                collection_of(
                    "// what this does
db.users.find({})"
                ),
                "users"
            );
        }

        #[test]
        fn a_block_comment_before_the_statement_is_skipped() {
            assert_eq!(
                collection_of(
                    "/* what this does */
db.users.find({})"
                ),
                "users"
            );
            assert_eq!(collection_of("/* inline */ db.users.find({})"), "users");
        }

        #[test]
        fn several_comments_and_blank_lines_are_skipped() {
            let src = "
// one

/* two */
  // three

db.users.find({});
";
            assert_eq!(collection_of(src), "users");
        }

        #[test]
        fn a_comment_after_the_statement_still_costs_nothing() {
            // `finish` stops at the first thing that is not a chained
            // `.modifier(`, so trailing trivia was already ignored — pinned
            // here so a future trailing-trim never has to be re-derived.
            assert_eq!(collection_of("db.users.find({}) // and this"), "users");
            assert_eq!(collection_of("db.users.find({}); // and this"), "users");
        }

        #[test]
        fn a_second_statement_is_refused_rather_than_silently_dropped() {
            // Only the first used to run, and the result looked like success.
            for src in [
                "db.a.countDocuments({})\ndb.b.countDocuments({})",
                "db.a.countDocuments({}); db.b.countDocuments({})",
                "db.a.find({}).limit(1)\ndb.b.find({})",
            ] {
                let err = parse(src).expect_err(src).to_string();
                assert!(err.contains("unexpected text after the statement"), "{err}");
                assert!(err.contains("db.b"), "{err}");
            }
        }

        #[test]
        fn trivia_and_a_terminator_after_the_statement_are_still_fine() {
            assert_eq!(collection_of("db.users.find({});"), "users");
            assert_eq!(collection_of("db.users.find({});\n"), "users");
            assert_eq!(collection_of("db.users.find({}) /* done */"), "users");
            assert_eq!(
                collection_of("db.users.find({}); // and this\n// more"),
                "users"
            );
            // A chained modifier on the next line is still the same statement.
            assert_eq!(
                collection_of("db.users.find({})\n  .sort({ a: 1 })\n  .limit(2)"),
                "users"
            );
        }

        #[test]
        fn a_comment_does_not_smuggle_a_statement_past_the_check() {
            // A buffer with nothing but commentary is still not a statement,
            // and an unterminated block comment swallows the rest rather than
            // leaving a half-read one behind.
            for sql in ["// db.users.find({})", "/* db.users.find({})", "   "] {
                assert!(parse(sql).is_err(), "{sql}");
                assert!(!looks_like_mongo(sql), "{sql}");
            }
        }

        #[test]
        fn a_commented_statement_keeps_its_write_classification() {
            // The pair is an authorisation decision (`db::classify`): before
            // this, `looks_like_mongo` said "not Mongo" for a commented
            // `deleteMany({})`, so the unfiltered-write guard never ran the
            // Mongo parser that would have caught it.
            let bare = parse("db.users.deleteMany({})").unwrap();
            let noted = parse(
                "// cleanup
db.users.deleteMany({})",
            )
            .unwrap();
            assert!(bare.op.is_unfiltered_write());
            assert!(noted.op.is_unfiltered_write());
            assert_eq!(bare.op.class(), noted.op.class());
        }
    }

    /// The message is the only place a caller learns what the grammar covers,
    /// so it must not drift from the arms above.
    #[test]
    fn unsupported_method_message_lists_the_new_operations() {
        let err = parse("db.t.frobnicate({})").unwrap_err().to_string();
        for method in [
            "createIndex",
            "dropIndex",
            "hideIndex",
            "drop",
            "renameCollection",
        ] {
            assert!(err.contains(method), "{method} missing from: {err}");
        }
    }
}
