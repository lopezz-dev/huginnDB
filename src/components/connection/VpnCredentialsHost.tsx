/**
 * The prompt for the username and password a VPN profile signs in with — see
 * `stores/dialogs/vpnCredentialsRequest.ts` for who asks. What is typed is
 * stored (keychain, or the vault while the app lock is on) before the prompt
 * closes; there is no "use once" in v1, and Settings → VPN can forget it.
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
import { useAsyncSubmit } from "@/lib/useAsyncSubmit";
import { useVpnCredentialsRequest } from "@/stores/dialogs/vpnCredentialsRequest";
import { useVpnProfiles } from "@/stores/session/vpnProfiles";

export function VpnCredentialsHost() {
  const { t } = useTranslation();
  const current = useVpnCredentialsRequest((s) => s.current);
  const resolve = useVpnCredentialsRequest((s) => s.resolve);
  const setCredentials = useVpnProfiles((s) => s.setCredentials);
  const [username, setUsername] = useState("");
  const [password, setPassword] = useState("");
  const { submitting, error, run, clearError } = useAsyncSubmit();

  // A fresh prompt starts from the profile's stored username and an empty
  // password: the last prompt's password must never carry over.
  const askedFor = current?.profile.id ?? null;
  useEffect(() => {
    setUsername(current?.profile.username ?? "");
    setPassword("");
    clearError();
    // Keyed on the id, not on `current`: the username is read when the
    // profile asked about changes, and typing must never reset the fields.
  }, [askedFor]);

  const needsPassword =
    current?.purpose === "connect" || !current?.profile.hasPassword;
  // Decided from the stored username, not the field: the field is still empty
  // on the render that mounts the inputs, before the effect above fills it.
  const hasStoredUsername = !!current?.profile.username;
  const valid = username.trim() !== "" && (!needsPassword || password !== "");

  const submit = () => {
    if (!current || !valid || submitting) return;
    const { profile } = current;
    run(async () => {
      const saved = await setCredentials(
        profile.id,
        username.trim(),
        password === "" ? undefined : password,
      );
      resolve(saved);
    });
  };

  return (
    <Dialog open={!!current} onOpenChange={(open) => !open && resolve(null)}>
      {current && (
        <DialogContent tier="prompt">
          <DialogHeader>
            <DialogTitle className="text-sm">
              {t("vpn.credentials.title", { name: current.profile.name })}
            </DialogTitle>
          </DialogHeader>
          <DialogBody>
            <DialogDescription className="text-xs">
              {current.purpose === "connect"
                ? t("vpn.credentials.connectBody")
                : t("vpn.credentials.editBody")}
            </DialogDescription>
            {/* Two inputs and no submit button, so Enter is handled here:
                a form only submits on Enter by itself with one field. */}
            <div
              className="mt-3 grid gap-2"
              onKeyDown={(e) => {
                if (e.key === "Enter") {
                  e.preventDefault();
                  submit();
                }
              }}
            >
              <Input
                autoFocus={!hasStoredUsername}
                autoComplete="username"
                aria-label={t("vpn.credentials.username")}
                placeholder={t("vpn.credentials.username")}
                value={username}
                onChange={(e) => setUsername(e.target.value)}
              />
              <Input
                type="password"
                autoFocus={hasStoredUsername}
                autoComplete="current-password"
                aria-label={t("vpn.credentials.password")}
                placeholder={
                  needsPassword
                    ? t("vpn.credentials.password")
                    : t("vpn.credentials.passwordKeepPlaceholder")
                }
                value={password}
                onChange={(e) => setPassword(e.target.value)}
              />
            </div>
            {error && (
              <p className="mt-2 break-words text-xs text-destructive">{error}</p>
            )}
          </DialogBody>
          <DialogActions
            onCancel={() => resolve(null)}
            cancelLabel={t("common.cancel")}
            confirmLabel={
              current.purpose === "connect"
                ? t("vpn.credentials.connect")
                : t("common.save")
            }
            onConfirm={submit}
            confirmDisabled={!valid || submitting}
          />
        </DialogContent>
      )}
    </Dialog>
  );
}
