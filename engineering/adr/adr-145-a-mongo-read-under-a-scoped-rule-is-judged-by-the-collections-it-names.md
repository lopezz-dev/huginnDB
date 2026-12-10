---
id: 145
type: adr
status: accepted
date: 2026-12-10
tags: [policy, security, mongodb]
triggered_by_external_trap: false
related: [93, 94, 95, 96, 113]
supersedes: []
superseded_by: null
amends: [94]
---

# ADR #145: Under a rule that limits relations, a free MongoDB read is judged by the collections it names

D3 withholds free text under any rule that limits databases or relations, because no text check can say which relations a SQL statement touches. A mongosh command is not text in that sense once `db::mongo::shell::parse` has read it: the parsed command is the structure the executor runs, and it names its collection and every other one a `$lookup`, `$graphLookup` or `$unionWith` pulls in. So a free MongoDB **read** whose collections are all known is now judged collection by collection, like a browse of each, for the AI and for people alike. Anything the walk does not recognise falls back to D3.

**Decision:** `policy::statement_needs` maps a mongosh read that parses, and whose reach `db::mongo::reach` can name, to `Need::MongoRead { collections }`, which needs `select` on each collection on a MongoDB profile and is `FreeSql(SELECT)` on any other driver. Writes, unknown shapes and SQL keep D3.

**Alternatives rejected:**

- A second, unscoped `select` rule beside the scoped one (what ITB deployed first for its `nexus` role) — it works, but it opens every collection on the server to reading, so the scoped rule's relation list stops meaning anything for reads. The administrator who wrote it read it, correctly, as a contradiction.
- Asking the server which namespaces a command touches (`explain`) — a round trip per read, `explain` privileges the role may not hold, and its output does not reliably list the namespaces of nested `$lookup` pipelines either.
- Emitting a `Need::Relation` per collection from `needs_of`, with no new variant — the driver is not known there, so mongosh-shaped text sent to a SQL connection would have bypassed D3. The variant lets the resolver, which knows the profile, decide.
- Doing the same for SQL — not possible airtight (views, functions, dynamic SQL, catalogs; ADR #94 and `docs/POLICY_ROADMAP.md` §6.3). D3 stands there.
- Including free writes — the reach of a write is its collection, but under column limits (ADR #113) the fields an update or insert writes would have to be read too. Left for its own change; free writes keep D3.

## Context

ITB's managed policy gives the `nexus` role one MongoDB database and seven collections. A colleague's AI could not answer "how many open tasks do I have": `run_query` was refused under the scoped rule, and `browse_table` takes no filter, so the only way was paging 66 000 documents 200 at a time. The quick fix was a second rule without limits granting `select`, which made the relation list decorative for reads. The question the administrator asked — "why does one rule open the database the other one limits?" — has no good answer, because the policy could not express "free reads on these collections".

The aggregation editor already judged a pipeline without joins as a read of its source (`commands::guard::pipeline`); it found joins by searching the stage text for `$lookup`. That scan is gone too: the same walk now reads the parsed stages.

## Consequences

- **`db::mongo::reach`** owns the question "which collections does this read reach". It is pure, works on the parsed `ParsedCommand` / stage documents, and fails closed: a stage that is not a one-key document, a `from` that is not a plain name (the `{ db, coll }` form reaches another database), a sub-pipeline that is not an array of documents, and the stages that report on the server rather than the collection (`$currentOp`, `$listSessions`, `$listLocalSessions`, `$listCatalog`, `$listClusterCatalog`, `$listSampledQueries`, `$queryStats`, `$querySettings`, `$shardedDataDistribution`) all make the reach unknown. `of_command` is an exhaustive match on `MongoOp` (convention #49): a new operation must state whether it is a read with a known reach before it compiles. Adding a stage that reads another namespace to MongoDB means adding it here.
- **`policy::statement_needs`** is the one mapping from free text to a need. `policy::enforce::needs_of` (the AI, ADR #94) and `commands::guard::free_sql` / `free_sql_batch` (people, ADR #95) both call it, so the two cannot judge the same text differently.
- **`Need::MongoRead`** is judged in `Ctx::decide` as `Relation { schema: None, name, SELECT }` per collection, against the connection's database. A connection with no database and a rule that names databases is not covered, so it is refused — the fail-closed direction.
- **Two flags where there was one.** `Ctx::free_sql_blocked` still says whether free text of any kind is withheld: the SQL file import, a view's body, `mongosh` and the AI's `pulse_explain` keep it. `Ctx::free_read_blocked` says whether free *reads* are, which on MongoDB is "no rule here grants `select`". `ConnectionAccess` and `RulePolicy` carry both (`free_sql`, `free_read`); the query editor, the "New query" entries and the AI panel's `run_query` follow `free_read`. The interface's lock stays advisory (ADR #96): each statement is still refused by the backend if it reaches a hidden collection.
- **Why trusting the parse is not ADR #93's mistake.** ADR #93 is about a classifier reading text that the server then reads differently. Here the needs are taken from the same `ParsedCommand` the executor sends, and anything the parser does not understand is refused by the executor as well. What `reach` cannot vouch for it does not guess at.
- **What a scoped Mongo rule now allows that it did not:** a person or their AI can run any read on the collections the rule names, joins between them included, with filters, projections, sorts and aggregations. Nothing outside those collections, and no write, changed.
