/**
 * The prompt for what a VPN server asks of the person mid-connect — usually a
 * one-time code, from the profile's `static-challenge` or from the server
 * itself (ADR #149). The agent asks; this shows the question and sends the
 * answer back with `answer_vpn_challenge`. Cancelling stops the VPN, which is
 * how the protocol declines: the connection waiting on it fails with "was
 * stopped".
 *
 * Driven by `useVpnSessions`, not by a request store: the question arrives as
 * a session state on every window at once. Whichever window answers first
 * wins; the session's next state is no longer `needs_response`, so the prompt
 * closes everywhere else by itself. A new `challenge_id` (a wrong code asked
 * again) starts the prompt empty.
 *
 * Mounted once per window, like `PasswordPromptHost`.
 */

import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import {
  Dialog,
  DialogBody,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { DialogActions } from "@/components/ui/dialog-actions";
import { Input } from "@/components/ui/input";
import { api } from "@/lib/tauri";
import { vpnDisplayName } from "@/lib/vpn/names";
import { useVpnProfiles } from "@/stores/session/vpnProfiles";
import {
  pendingVpnChallenge,
  useVpnSessions,
} from "@/stores/session/vpnSessions";

export function VpnChallengeHost() {
  const { t } = useTranslation();
  const pending = useVpnSessions((s) => pendingVpnChallenge(s.sessions));
  const profiles = useVpnProfiles((s) => s.profiles);
  const [response, setResponse] = useState("");
  // Not `useAsyncSubmit`: it stays busy after a success, and here a success
  // can be followed by the same prompt asking again (a rejected code).
  const [submitting, setSubmitting] = useState(false);
  const [error, setError] = useState<string | null>(null);

  // Keyed on the session and the challenge id: a re-asked code is a new
  // question and must not show the rejected one.
  const askedFor = pending ? `${pending.name}\u0000${pending.challenge_id}` : null;
  useEffect(() => {
    setResponse("");
    setSubmitting(false);
    setError(null);
  }, [askedFor]);

  const submit = () => {
    if (!pending || response === "" || submitting) return;
    const { name, challenge_id } = pending;
    // The prompt closes when the session moves on, not here: the state that
    // follows an answer is what says whether it was accepted.
    setSubmitting(true);
    setError(null);
    api.answerVpnChallenge(name, challenge_id, response).catch((e: unknown) => {
      setError(String(e));
      setSubmitting(false);
    });
  };

  const decline = () => {
    if (!pending) return;
    void api.stopVpn(pending.name).catch(() => {
      // Already gone: the session ended on its own while the prompt was open.
    });
  };

  return (
    <Dialog open={!!pending} onOpenChange={(open) => !open && decline()}>
      {pending && (
        <DialogContent tier="prompt">
          <DialogHeader>
            <DialogTitle className="text-sm">
              {t("vpn.challenge.title", {
                name: vpnDisplayName(profiles, pending.name),
              })}
            </DialogTitle>
          </DialogHeader>
          <DialogBody>
            <DialogDescription className="text-xs">
              {pending.prompt || t("vpn.challenge.defaultPrompt")}
            </DialogDescription>
            <form
              className="mt-3"
              onSubmit={(e) => {
                e.preventDefault();
                submit();
              }}
            >
              <Input
                type={pending.echo ? "text" : "password"}
                autoFocus
                autoComplete="one-time-code"
                inputMode={pending.echo ? "numeric" : undefined}
                aria-label={t("vpn.challenge.response")}
                placeholder={t("vpn.challenge.response")}
                value={response}
                onChange={(e) => setResponse(e.target.value)}
              />
            </form>
            {error && (
              <p className="mt-2 break-words text-xs text-destructive">{error}</p>
            )}
          </DialogBody>
          <DialogActions
            onCancel={decline}
            cancelLabel={t("vpn.challenge.cancel")}
            confirmLabel={t("vpn.challenge.send")}
            onConfirm={submit}
            confirmDisabled={response === "" || submitting}
          />
        </DialogContent>
      )}
    </Dialog>
  );
}
