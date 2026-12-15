/**
 * The connection dialog's Network tab when the route is "VPN": which imported
 * profile the connection goes through, what that profile needs to sign in,
 * and a way to import one without leaving the dialog. Everything else about
 * profiles — rename, delete, forget a password — is Settings → VPN's, linked
 * from here.
 *
 * The connection stores the profile's *name* (ADR #149), so a name this
 * machine has no profile for is shown as such rather than dropped: it may
 * come from a shared origin whose VPN has not been imported here yet.
 */

import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { FileUp, KeyRound, Settings2 } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Label } from "@/components/ui/label";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select";
import { useSettingsDialog } from "@/components/settings/useSettingsDialog";
import { importVpnProfileFromPicker } from "@/lib/vpn/importProfile";
import { findVpnProfile, vpnCredentialsMissing } from "@/lib/vpn/names";
import { useVpnCredentialsRequest } from "@/stores/dialogs/vpnCredentialsRequest";
import { useVpnProfiles } from "@/stores/session/vpnProfiles";

/** Radix Select cannot hold "" as an item value. */
const MISSING = "\u0000missing";

export function VpnRouteFields({
  value,
  onChange,
  disabled,
}: {
  /** The VPN name the connection stores ("" for none chosen yet). */
  value: string;
  onChange: (name: string) => void;
  /** A connection from a shared origin is read-only here. */
  disabled?: boolean;
}) {
  const { t } = useTranslation();
  const profiles = useVpnProfiles((s) => s.profiles);
  const loaded = useVpnProfiles((s) => s.loaded);
  const refresh = useVpnProfiles((s) => s.refresh);
  const [error, setError] = useState<string | null>(null);
  const [importing, setImporting] = useState(false);

  useEffect(() => {
    if (!loaded) {
      refresh().catch((e: unknown) => setError(String(e)));
    }
  }, [loaded, refresh]);

  const selected = findVpnProfile(profiles, value);
  const missing = value.trim() !== "" && loaded && !selected;

  const onImport = async () => {
    setError(null);
    setImporting(true);
    try {
      const imported = await importVpnProfileFromPicker(
        t("vpn.import.pickTitle"),
      );
      if (imported) onChange(imported.name);
    } catch (e) {
      setError(String(e));
    } finally {
      setImporting(false);
    }
  };

  const onCredentials = () => {
    if (!selected) return;
    void useVpnCredentialsRequest
      .getState()
      .request({ profile: selected, purpose: "edit" });
  };

  return (
    <div className="grid gap-3">
      <div className="grid min-w-0 gap-1">
        <Label>{t("connectionDialog.network.vpnProfile")}</Label>
        <div className="flex items-center gap-2">
          <Select
            value={selected ? selected.name : missing ? MISSING : undefined}
            onValueChange={(v) => v !== MISSING && onChange(v)}
            disabled={disabled}
          >
            <SelectTrigger className="min-w-0 flex-1">
              <SelectValue
                placeholder={
                  profiles.length === 0
                    ? t("connectionDialog.network.noProfiles")
                    : t("connectionDialog.network.chooseProfile")
                }
              />
            </SelectTrigger>
            <SelectContent>
              {missing && (
                <SelectItem value={MISSING} disabled>
                  {t("connectionDialog.network.missingOption", { name: value })}
                </SelectItem>
              )}
              {profiles.map((p) => (
                <SelectItem key={p.id} value={p.name}>
                  {p.name}
                </SelectItem>
              ))}
            </SelectContent>
          </Select>
          <Button
            variant="outline"
            size="sm"
            icon={FileUp}
            onClick={() => void onImport()}
            disabled={disabled || importing}
          >
            {t("connectionDialog.network.import")}
          </Button>
        </div>
        <p className="text-2xs leading-snug text-muted-foreground">
          {t("connectionDialog.network.vpnHint")}
        </p>
      </div>

      {missing && (
        <p className="rounded-md border border-warning/40 bg-warning/10 px-2.5 py-2 text-2xs text-foreground">
          {t("connectionDialog.network.missing", { name: value })}
        </p>
      )}

      {selected && (
        <div className="grid gap-1 rounded-md border border-border px-3 py-2 text-xs">
          <div className="flex justify-between gap-2">
            <span className="text-muted-foreground">
              {t("connectionDialog.network.server")}
            </span>
            <span className="truncate font-mono">{selected.remote}</span>
          </div>
          {selected.needsUserPass && (
            <div className="flex items-center justify-between gap-2">
              <span className="text-muted-foreground">
                {vpnCredentialsMissing(selected)
                  ? t("connectionDialog.network.credentialsMissing")
                  : t("connectionDialog.network.credentialsStored", {
                      user: selected.username,
                    })}
              </span>
              <Button
                variant="ghost"
                size="xs"
                icon={KeyRound}
                onClick={onCredentials}
                disabled={disabled}
              >
                {t("connectionDialog.network.credentials")}
              </Button>
            </div>
          )}
          {selected.challenge && (
            <p className="text-muted-foreground">
              {t("connectionDialog.network.asksCode")}
            </p>
          )}
        </div>
      )}

      {error && <p className="break-words text-xs text-destructive">{error}</p>}

      <div>
        <Button
          variant="ghost"
          size="xs"
          icon={Settings2}
          onClick={() => useSettingsDialog.getState().openAt("vpn")}
        >
          {t("connectionDialog.network.manage")}
        </Button>
      </div>
    </div>
  );
}
