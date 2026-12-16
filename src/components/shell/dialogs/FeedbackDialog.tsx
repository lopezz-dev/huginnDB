/**
 * In-app issue reporter. Lets the user file a **bug** or a **feature request**
 * to the project's GitHub tracker without leaving HuginnDB.
 *
 * Delivery is handled in Rust (`commands::feedback`): with a stored GitHub PAT
 * the issue is created via the API and we link to it; without one we open a
 * pre-filled `issues/new` page in the browser. The PAT is stored in the OS
 * keychain — configurable from the collapsible section at the bottom.
 */

import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { notify } from "@/lib/notify";
import { Bug, Lightbulb, KeyRound } from "lucide-react";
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
import { PasswordInput } from "@/components/common/PasswordInput";
import { Textarea } from "@/components/ui/textarea";
import { Segmented } from "@/components/ui/segmented";
import { Label } from "@/components/ui/label";
import { Switch } from "@/components/ui/switch";
import { api } from "@/lib/tauri";
import { useFeedbackDialog } from "@/stores/dialogs/feedbackDialog";
import { useDiscardGuard } from "@/lib/discardGuard";
import type { Diagnostics, FeedbackKind } from "@/types";

/** Render the optional diagnostics markdown block appended to the body. */
function diagnosticsBlock(d: Diagnostics): string {
  return [
    "",
    "---",
    "_Diagnostics_",
    `- HuginnDB: ${d.app_version}`,
    `- OS: ${d.os} (${d.arch})`,
  ].join("\n");
}

export function FeedbackDialog() {
  const { t } = useTranslation();
  const open = useFeedbackDialog((s) => s.open);
  const prefill = useFeedbackDialog((s) => s.prefill);
  const setOpen = useFeedbackDialog((s) => s.setOpen);

  const [kind, setKind] = useState<FeedbackKind>("bug");
  const [title, setTitle] = useState("");
  const [description, setDescription] = useState("");
  const [includeDiagnostics, setIncludeDiagnostics] = useState(true);
  const [submitting, setSubmitting] = useState(false);

  // PAT configuration (collapsible).
  const [hasPat, setHasPat] = useState(false);
  const [showPatField, setShowPatField] = useState(false);
  const [patInput, setPatInput] = useState("");

  // (Re)initialise whenever the dialog opens. Pull the prefill (if any) and
  // refresh whether a token is configured so the submit hint is accurate.
  useEffect(() => {
    if (!open) return;
    setKind(prefill?.kind ?? "bug");
    setTitle(prefill?.title ?? "");
    setDescription(prefill?.description ?? "");
    setIncludeDiagnostics(true);
    setShowPatField(false);
    setPatInput("");
    void api
      .hasGithubPat()
      .then(setHasPat)
      .catch(() => setHasPat(false));
  }, [open, prefill]);

  // The text the user wrote, against what the open-effect seeds from the
  // prefill. The kind and diagnostics toggles are one click to redo. A typed,
  // unsaved token counts too — only as "something is typed", so the secret
  // itself never enters the comparison.
  const dirty =
    title !== (prefill?.title ?? "") ||
    description !== (prefill?.description ?? "") ||
    patInput.trim() !== "";
  const discard = useDiscardGuard(dirty, setOpen);

  async function handleSavePat() {
    try {
      await api.setGithubPat(patInput);
      setHasPat(patInput.trim().length > 0);
      setShowPatField(false);
      setPatInput("");
      notify.success(t("feedback.patSaved"));
    } catch (e) {
      notify.error(String(e));
    }
  }

  async function handleClearPat() {
    try {
      await api.clearGithubPat();
      setHasPat(false);
      notify.success(t("feedback.patCleared"));
    } catch (e) {
      notify.error(String(e));
    }
  }

  /** Body shared by the GitHub and mailto paths. */
  async function buildBody(): Promise<string> {
    let body = description.trim();
    if (includeDiagnostics) {
      const diag = await api.getDiagnostics();
      body = `${body}\n${diagnosticsBlock(diag)}`;
    }
    return body;
  }

  async function handleMailto() {
    if (!title.trim()) return;
    setSubmitting(true);
    try {
      const body = await buildBody();
      const url = await api.mailtoReportUrl({
        kind,
        title: title.trim(),
        body,
      });
      await api.openUrl(url);
      notify.info(t("feedback.openedMailClient"));
      setOpen(false);
    } catch (e) {
      notify.error(String(e));
    } finally {
      setSubmitting(false);
    }
  }

  async function handleSubmit() {
    if (!title.trim()) return;
    setSubmitting(true);
    try {
      const body = await buildBody();
      const outcome = await api.submitIssue({
        kind,
        title: title.trim(),
        body,
      });
      if (outcome.created) {
        notify.success(t("feedback.created"), {
          actions: [
            {
              label: t("feedback.viewIssue"),
              variant: "primary",
              onClick: () => {
                void api.openUrl(outcome.url);
              },
            },
          ],
        });
      } else {
        // No token: open the pre-filled new-issue page for manual submission.
        await api.openUrl(outcome.url);
        notify.info(t("feedback.openedBrowser"));
      }
      setOpen(false);
    } catch (e) {
      notify.error(String(e));
    } finally {
      setSubmitting(false);
    }
  }

  const kinds: { id: FeedbackKind; label: string; icon: typeof Bug }[] = [
    { id: "bug", label: t("feedback.kindBug"), icon: Bug },
    { id: "feature", label: t("feedback.kindFeature"), icon: Lightbulb },
  ];

  return (
    <Dialog open={open} onOpenChange={discard.onOpenChange}>
      <DialogContent tier="panel">
        <DialogHeader>
          <DialogTitle>{t("feedback.title")}</DialogTitle>
          <DialogDescription>{t("feedback.description")}</DialogDescription>
        </DialogHeader>

        <DialogBody className="flex flex-col gap-3">
          {/* Kind toggle */}
          <Segmented
            value={kind}
            onValueChange={setKind}
            options={kinds.map((k) => {
              const Icon = k.icon;
              return {
                value: k.id,
                label: k.label,
                icon: <Icon className="h-3.5 w-3.5" />,
              };
            })}
          />

          <div className="flex flex-col gap-1.5">
            <Label htmlFor="feedback-title">{t("feedback.titleLabel")}</Label>
            <Input
              id="feedback-title"
              value={title}
              onChange={(e) => setTitle(e.target.value)}
              placeholder={t("feedback.titlePlaceholder")}
            />
          </div>

          <div className="flex flex-col gap-1.5">
            <Label htmlFor="feedback-desc">{t("feedback.descLabel")}</Label>
            <Textarea
              id="feedback-desc"
              value={description}
              onChange={(e) => setDescription(e.target.value)}
              rows={5}
              placeholder={t("feedback.descPlaceholder")}
              className="resize-y"
            />
          </div>

          <label className="flex items-center gap-2 text-xs text-muted-foreground">
            <Switch
              checked={includeDiagnostics}
              onCheckedChange={setIncludeDiagnostics}
            />
            {t("feedback.includeDiagnostics")}
          </label>

          {/* PAT configuration */}
          <div className="rounded-md border border-border bg-card/40 p-2.5">
            <div className="flex items-center justify-between gap-2">
              <span className="flex items-center gap-1.5 text-xs text-muted-foreground">
                <KeyRound className="h-3.5 w-3.5" />
                {hasPat ? t("feedback.patConfigured") : t("feedback.patNone")}
              </span>
              <div className="flex gap-1">
                {hasPat && (
                  <Button
                    type="button"
                    variant="ghost"
                    size="sm"
                    className="h-6 px-2 text-2xs"
                    onClick={handleClearPat}
                  >
                    {t("feedback.patClear")}
                  </Button>
                )}
                <Button
                  type="button"
                  variant="ghost"
                  size="sm"
                  className="h-6 px-2 text-2xs"
                  onClick={() => setShowPatField((v) => !v)}
                >
                  {hasPat ? t("feedback.patChange") : t("feedback.patAdd")}
                </Button>
              </div>
            </div>
            {showPatField && (
              <div className="mt-2 flex gap-2">
                <PasswordInput
                  value={patInput}
                  onChange={(e) => setPatInput(e.target.value)}
                  placeholder="ghp_…"
                  className="h-7 text-xs"
                />
                <Button
                  type="button"
                  size="sm"
                  className="h-7"
                  onClick={handleSavePat}
                  disabled={!patInput.trim()}
                >
                  {t("feedback.patSave")}
                </Button>
              </div>
            )}
            <p className="mt-1.5 text-2xs text-muted-foreground">
              {hasPat ? t("feedback.hintApi") : t("feedback.hintBrowser")}
            </p>
          </div>
        </DialogBody>

        <DialogFooter className="sm:justify-between">
          <Button
            variant="link"
            size="sm"
            className="h-auto p-0 text-xs text-muted-foreground"
            onClick={handleMailto}
            disabled={!title.trim() || submitting}
          >
            {t("feedback.noGithub")}
          </Button>
          <div className="flex gap-2">
            <Button variant="ghost" onClick={discard.requestClose}>
              {t("common.cancel")}
            </Button>
            <Button
              onClick={handleSubmit}
              disabled={!title.trim() || submitting}
            >
              {hasPat ? t("feedback.submit") : t("feedback.openBrowser")}
            </Button>
          </div>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
