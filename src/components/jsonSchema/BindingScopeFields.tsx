/**
 * Inline editor for one binding's four axes.
 *
 * Same shape as the draft row in `OriginsSection`: it expands under the table
 * rather than opening a dialog, so the rule stays visible next to the ones it
 * competes with.
 *
 * The connection axis is a `<NativeSelect>` over saved profiles rather than a text
 * field, because it is a uuid — nobody types one, and a typo would produce a rule
 * that silently never matches. The other three are free text, since the point of
 * a wildcard rule is to name tables and columns that may not exist yet.
 */

import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { NativeSelect } from "@/components/ui/native-select";
import { notify } from "@/lib/notify";
import { confirmDiscard } from "@/lib/confirmDestructive";

import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { useJsonSchemas } from "@/stores/jsonSchemas";
import { useConnections } from "@/stores/session/connections";
import type { JsonSchemaBinding } from "@/types";

interface Props {
  binding: JsonSchemaBinding;
  /** After a save, and after Cancel (which asks first when the row is
   *  dirty). */
  onClose: () => void;
  /** Whether the row holds edits not yet saved — for the section that owns
   *  the discard question (ADR #153). Reported `false` when the row closes. */
  onDirtyChange?: (dirty: boolean) => void;
}

export function BindingScopeFields({ binding, onClose, onDirtyChange }: Props) {
  const { t } = useTranslation();
  const schemas = useJsonSchemas((s) => s.schemas);
  const saveBinding = useJsonSchemas((s) => s.saveBinding);
  const profiles = useConnections((s) => s.profiles);
  const [draft, setDraft] = useState<JsonSchemaBinding>(binding);
  const [error, setError] = useState<string | null>(null);

  // Re-seed when a different row is opened, not on every render.
  useEffect(() => {
    setDraft(binding);
    setError(null);
  }, [binding.id]);

  // Against the binding the row was opened with: a brand-new rule is clean
  // until something is typed into it.
  const dirty = JSON.stringify(draft) !== JSON.stringify(binding);
  useEffect(() => {
    onDirtyChange?.(dirty);
  }, [dirty, onDirtyChange]);
  useEffect(() => () => onDirtyChange?.(false), [onDirtyChange]);

  function cancel() {
    if (!dirty) onClose();
    else void confirmDiscard().then((ok) => ok && onClose());
  }

  async function save() {
    try {
      await saveBinding(draft);
      onClose();
    } catch (e) {
      setError(String(e));
      notify.error(t("jsonSchemas.bindings.saveError", { message: String(e) }));
    }
  }

  const anyLabel = t("jsonSchemas.scope.dbSchemaAny");

  return (
    // A footer strip of the Bindings card it opens in, not a box of its own.
    <div className="space-y-2 border-t border-border/60 bg-muted/20 p-4">
      <div className="grid gap-2 sm:grid-cols-2">
        <div className="space-y-1">
          <Label className="text-2xs">
            {t("jsonSchemas.bindings.col.schema")}
          </Label>
          <NativeSelect
            value={draft.schemaId}
            onChange={(e) => setDraft({ ...draft, schemaId: e.target.value })}
            size="xs"
            className="w-full"
          >
            {schemas.map((s) => (
              <option key={s.id} value={s.id}>
                {s.name}
              </option>
            ))}
          </NativeSelect>
        </div>

        <div className="space-y-1">
          <Label className="text-2xs">
            {t("jsonSchemas.scope.connection")}
          </Label>
          <NativeSelect
            value={draft.connectionId ?? ""}
            onChange={(e) =>
              setDraft({ ...draft, connectionId: e.target.value || null })
            }
            size="xs"
            className="w-full"
          >
            <option value="">{t("jsonSchemas.scope.connectionAny")}</option>
            {profiles.map((p) => (
              <option key={p.id} value={p.id}>
                {p.name}
              </option>
            ))}
          </NativeSelect>
        </div>

        <div className="space-y-1">
          <Label className="text-2xs">{t("jsonSchemas.scope.dbSchema")}</Label>
          <Input
            value={draft.dbSchema ?? ""}
            onChange={(e) =>
              setDraft({ ...draft, dbSchema: e.target.value || null })
            }
            placeholder={anyLabel}
            className="h-7 font-mono text-xs"
          />
        </div>

        <div className="space-y-1">
          <Label className="text-2xs">{t("jsonSchemas.scope.table")}</Label>
          <Input
            value={draft.table ?? ""}
            onChange={(e) =>
              setDraft({ ...draft, table: e.target.value || null })
            }
            placeholder={t("jsonSchemas.scope.tablePlaceholder")}
            className="h-7 font-mono text-xs"
          />
        </div>

        <div className="space-y-1 sm:col-span-2">
          <Label className="text-2xs">{t("jsonSchemas.scope.column")}</Label>
          <Input
            value={draft.column}
            onChange={(e) => setDraft({ ...draft, column: e.target.value })}
            placeholder={t("jsonSchemas.scope.columnPlaceholder")}
            className="h-7 font-mono text-xs"
          />
        </div>
      </div>

      <p className="text-2xs text-muted-foreground">
        {t("jsonSchemas.scope.globHint")}
      </p>
      {error && <p className="text-2xs text-destructive">{error}</p>}

      <div className="flex items-center gap-2">
        <Button
          size="sm"
          onClick={() => void save()}
          disabled={!draft.column.trim()}
        >
          {t("common.save")}
        </Button>
        <Button size="sm" variant="ghost" onClick={cancel}>
          {t("common.cancel")}
        </Button>
      </div>
    </div>
  );
}
