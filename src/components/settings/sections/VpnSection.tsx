/**
 * Settings → VPN: the OpenVPN profiles this machine has imported (issue #373,
 * ADR #148) — import, rename, delete, and the username and password each one
 * signs in with. A connection chooses its VPN in the connection dialog's
 * Network tab; this is where profiles themselves are looked after.
 *
 * A connection refers to its VPN by name (ADR #149), so the two operations
 * that change what a name points at say so before they happen: a rename
 * carries along the connections this machine may edit (and names the ones
 * from a shared origin it cannot), a delete counts the connections left
 * pointing at nothing.
 */

import { useEffect, useMemo, useState } from "react";
import { useTranslation } from "react-i18next";
import { FileUp, KeyRound, KeySquare, PencilLine, Trash2, Waypoints } from "lucide-react";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { IconButton } from "@/components/ui/icon-button";
import { NamePromptDialog } from "@/components/schema/dialogs/NamePromptDialog";
import { confirmIrreversible } from "@/lib/confirmDestructive";
import { notify } from "@/lib/notify";
import { importVpnProfileFromPicker } from "@/lib/vpn/importProfile";
import { connectionsUsingVpn, vpnCredentialsMissing, vpnNameKey } from "@/lib/vpn/names";
import { useVpnCredentialsRequest } from "@/stores/dialogs/vpnCredentialsRequest";
import { useConnections } from "@/stores/session/connections";
import { useVpnProfiles } from "@/stores/session/vpnProfiles";
import { useVpnSessions } from "@/stores/session/vpnSessions";
import type { VpnProfileInfo } from "@/types";
import { PrefGroup } from "./PrefGroup";

export function VpnSection() {
  const { t } = useTranslation();
  const profiles = useVpnProfiles((s) => s.profiles);
  const refresh = useVpnProfiles((s) => s.refresh);
  const rename = useVpnProfiles((s) => s.rename);
  const remove = useVpnProfiles((s) => s.remove);
  const forgetPassword = useVpnProfiles((s) => s.forgetPassword);
  const connections = useConnections((s) => s.profiles);
  const sessions = useVpnSessions((s) => s.sessions);
  const [renaming, setRenaming] = useState<VpnProfileInfo | null>(null);
  const [importing, setImporting] = useState(false);

  useEffect(() => {
    refresh().catch((e: unknown) =>
      notify.error(t("vpn.settings.loadFailed"), { description: String(e) }),
    );
  }, [refresh, t]);

  const onImport = async () => {
    setImporting(true);
    try {
      const imported = await importVpnProfileFromPicker(t("vpn.import.pickTitle"));
      if (imported) {
        notify.success(t("vpn.import.done", { name: imported.name }));
      }
    } catch (e) {
      notify.error(t("vpn.import.failed"), { description: String(e) });
    } finally {
      setImporting(false);
    }
  };

  const onDelete = async (profile: VpnProfileInfo) => {
    const { editable, fromOrigin } = connectionsUsingVpn(connections, profile.name);
    const used = editable.length + fromOrigin.length;
    const message =
      used > 0
        ? t("vpn.settings.deleteConfirmUsed", { name: profile.name, count: used })
        : t("vpn.settings.deleteConfirm", { name: profile.name });
    if (!(await confirmIrreversible(message))) return;
    try {
      await remove(profile.id);
    } catch (e) {
      notify.error(t("vpn.settings.deleteFailed"), { description: String(e) });
    }
  };

  const onForget = async (profile: VpnProfileInfo) => {
    try {
      await forgetPassword(profile.id);
    } catch (e) {
      notify.error(t("vpn.settings.forgetFailed"), { description: String(e) });
    }
  };

  return (
    <div className="grid gap-4">
      <PrefGroup
        title={t("vpn.settings.listTitle")}
        action={
          <Button
            size="xs"
            variant="outline"
            icon={FileUp}
            loading={importing}
            onClick={() => void onImport()}
          >
            {t("vpn.settings.import")}
          </Button>
        }
      >
        {profiles.length === 0 ? (
          <p className="px-4 py-5 text-center text-xs text-muted-foreground">
            {t("vpn.settings.empty")}
          </p>
        ) : (
          <div className="divide-y divide-border/60">
            {profiles.map((p) => {
              const { editable, fromOrigin } = connectionsUsingVpn(connections, p.name);
              const used = editable.length + fromOrigin.length;
              const session = sessions[vpnNameKey(p.name)];
              return (
                <div key={p.id} className="flex items-start gap-3 px-4 py-3">
                  <Waypoints className="mt-0.5 h-4 w-4 shrink-0 text-muted-foreground" />
                  <div className="min-w-0 flex-1">
                    <div className="flex items-center gap-2">
                      <span className="truncate text-sm">{p.name}</span>
                      {session && (
                        <Badge size="xs" tone={session.state === "up" ? "brand" : "neutral"}>
                          {t(`vpn.state.${session.state}`)}
                        </Badge>
                      )}
                    </div>
                    <div className="truncate font-mono text-2xs text-muted-foreground">
                      {p.remote}
                    </div>
                    <div className="text-2xs text-muted-foreground">
                      {[
                        p.needsUserPass
                          ? vpnCredentialsMissing(p)
                            ? t("vpn.settings.credentialsMissing")
                            : t("vpn.settings.credentialsStored", { user: p.username })
                          : t("vpn.settings.noCredentials"),
                        p.challenge ? t("vpn.settings.asksCode") : null,
                        t("vpn.settings.usedBy", { count: used }),
                      ]
                        .filter(Boolean)
                        .join(" · ")}
                    </div>
                  </div>
                  <div className="flex shrink-0 items-center gap-1">
                    {p.needsUserPass && (
                      <IconButton
                        icon={KeyRound}
                        label={t("vpn.settings.credentials")}
                        onClick={() =>
                          void useVpnCredentialsRequest
                            .getState()
                            .request({ profile: p, purpose: "edit" })
                        }
                      />
                    )}
                    {p.hasPassword && (
                      <IconButton
                        icon={KeySquare}
                        label={t("vpn.settings.forgetPassword")}
                        onClick={() => void onForget(p)}
                      />
                    )}
                    <IconButton
                      icon={PencilLine}
                      label={t("vpn.settings.rename")}
                      onClick={() => setRenaming(p)}
                    />
                    <IconButton
                      icon={Trash2}
                      tone="destructive"
                      label={t("vpn.settings.delete")}
                      onClick={() => void onDelete(p)}
                    />
                  </div>
                </div>
              );
            })}
          </div>
        )}
      </PrefGroup>
      <p className="px-1 text-2xs leading-snug text-muted-foreground">
        {t("vpn.settings.footnote")}
      </p>
      {renaming && (
        <RenameVpnDialog profile={renaming} onRename={rename} onClose={() => setRenaming(null)} />
      )}
    </div>
  );
}

function RenameVpnDialog({
  profile,
  onRename,
  onClose,
}: {
  profile: VpnProfileInfo;
  onRename: (id: string, name: string) => Promise<number>;
  onClose: () => void;
}) {
  const { t } = useTranslation();
  const connections = useConnections((s) => s.profiles);
  const { editable, fromOrigin } = useMemo(
    () => connectionsUsingVpn(connections, profile.name),
    [connections, profile.name],
  );
  return (
    <NamePromptDialog
      title={t("vpn.settings.renameTitle", { name: profile.name })}
      description={t("vpn.settings.renameDescription")}
      placeholder={t("vpn.settings.namePlaceholder")}
      initialValue={profile.name}
      submitLabel={t("vpn.settings.rename")}
      submittingLabel={t("vpn.settings.renaming")}
      formatError={(message) => t("vpn.settings.renameFailed", { message })}
      canSubmit={(name) => name !== profile.name}
      onClose={onClose}
      onSubmit={async (name) => {
        await onRename(profile.id, name);
        onClose();
      }}
    >
      {(editable.length > 0 || fromOrigin.length > 0) && (
        <div className="mt-2 grid gap-1 text-2xs text-muted-foreground">
          {editable.length > 0 && (
            <p>{t("vpn.settings.renameUpdates", { count: editable.length })}</p>
          )}
          {fromOrigin.length > 0 && (
            <p className="text-warning">
              {t("vpn.settings.renameFromOrigin", {
                count: fromOrigin.length,
                name: profile.name,
              })}
            </p>
          )}
        </div>
      )}
    </NamePromptDialog>
  );
}
