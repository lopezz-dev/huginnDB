/**
 * Modal for saving the current SQL query into the library, or editing
 * an existing entry. Tag-list parsing is intentionally trivial (split
 * on commas) so the input stays free-form.
 */

import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { notify } from "@/lib/notify";
import {
  Dialog,
  DialogBody,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Textarea } from "@/components/ui/textarea";
import { Label } from "@/components/ui/label";
import { useSavedQueries, type SavedQuery } from "@/stores/query/savedQueries";
import { useDiscardGuard } from "@/lib/discardGuard";

interface Props {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  sql: string;
  connectionId: string | null;
  existing?: SavedQuery | null;
  /** Called with the SQL that was saved — a query tab records it as its
   *  saved baseline, so closing it asks nothing until it changes (ADR #153). */
  onSaved?: (sql: string) => void;
}

export function SaveQueryDialog({
  open,
  onOpenChange,
  sql,
  connectionId,
  existing,
  onSaved,
}: Props) {
  const { t } = useTranslation();
  const add = useSavedQueries((s) => s.add);
  const update = useSavedQueries((s) => s.update);

  const [name, setName] = useState("");
  const [description, setDescription] = useState("");
  const [tags, setTags] = useState("");

  useEffect(() => {
    if (!open) return;
    if (existing) {
      setName(existing.name);
      setDescription(existing.description);
      setTags(existing.tags.join(", "));
    } else {
      setName("");
      setDescription("");
      setTags("");
    }
  }, [open, existing]);

  // Baseline is what the effect above seeds on open: the entry being edited,
  // or three empty fields for a new one.
  const dirty = existing
    ? name !== existing.name ||
      description !== existing.description ||
      tags !== existing.tags.join(", ")
    : name !== "" || description !== "" || tags !== "";
  const discard = useDiscardGuard(dirty, onOpenChange);

  function handleSave() {
    const tagList = tags
      .split(",")
      .map((t) => t.trim())
      .filter(Boolean);
    if (existing) {
      update(existing.id, { name, description, tags: tagList, sql });
      notify.success(t("saveQuery.updatedToast", { name: name || existing.name }));
    } else {
      const saved = add({
        name: name || t("saveQuery.untitled"),
        description,
        tags: tagList,
        sql,
        connectionId,
      });
      notify.success(t("saveQuery.savedToast", { name: saved.name }));
    }
    onSaved?.(sql);
    onOpenChange(false);
  }

  return (
    <Dialog open={open} onOpenChange={discard.onOpenChange}>
      <DialogContent tier="panel">
        <DialogHeader>
          <DialogTitle>
            {existing ? t("saveQuery.titleUpdate") : t("saveQuery.titleSave")}
          </DialogTitle>
          <DialogDescription>{t("saveQuery.description")}</DialogDescription>
        </DialogHeader>
        <DialogBody className="grid gap-3">
          <div className="grid gap-1">
            <Label>{t("saveQuery.name")}</Label>
            <Input value={name} onChange={(e) => setName(e.target.value)} autoFocus />
          </div>
          <div className="grid gap-1">
            <Label>{t("saveQuery.descriptionLabel")}</Label>
            <Textarea
              value={description}
              onChange={(e) => setDescription(e.target.value)}
              placeholder={t("saveQuery.descriptionPlaceholder")}
              rows={3}
              className="resize-y"
            />
          </div>
          <div className="grid gap-1">
            <Label>{t("saveQuery.tagsLabel")}</Label>
            <Input
              value={tags}
              onChange={(e) => setTags(e.target.value)}
              placeholder={t("saveQuery.tagsPlaceholder")}
            />
          </div>
        </DialogBody>
        <DialogFooter>
          <Button variant="ghost" onClick={discard.requestClose}>
            {t("common.cancel")}
          </Button>
          <Button onClick={handleSave} disabled={!name.trim()}>
            {existing ? t("saveQuery.submitUpdate") : t("saveQuery.submitSave")}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
