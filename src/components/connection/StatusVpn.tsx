/**
 * The status bar's VPN indicator: present only while a VPN session is up or
 * on its way (ADR #149), with each session's state and a way to disconnect
 * it. A session is shared by every connection through its profile and
 * outlives the last of them by a grace period, so this is also the one place
 * that shows a VPN still up after its connections closed.
 *
 * Reads `useVpnSessions`; renders nothing when it is empty, so an install
 * that never uses a VPN never sees it.
 */

import { useTranslation } from "react-i18next";
import { ChevronUp, Unplug, Waypoints } from "lucide-react";
import { Button } from "@/components/ui/button";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuLabel,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown";
import { IconButton } from "@/components/ui/icon-button";
import { SimpleTooltip } from "@/components/ui/tooltip";
import { notify } from "@/lib/notify";
import { disconnectVpn } from "@/lib/vpn/disconnect";
import { vpnDisplayName } from "@/lib/vpn/names";
import { cn } from "@/lib/utils";
import { useVpnProfiles } from "@/stores/session/vpnProfiles";
import { useVpnSessions } from "@/stores/session/vpnSessions";
import type { VpnSessionInfo } from "@/types";

function dotClass(session: VpnSessionInfo): string {
  switch (session.state) {
    case "up":
      return "bg-brand";
    case "reconnecting":
    case "needs_response":
      return "bg-warning";
    default:
      return "bg-muted-foreground/60";
  }
}

export function StatusVpn() {
  const { t } = useTranslation();
  const sessions = useVpnSessions((s) => s.sessions);
  const profiles = useVpnProfiles((s) => s.profiles);
  const list = Object.values(sessions);
  if (list.length === 0) return null;

  const allUp = list.every((s) => s.state === "up");
  const label =
    list.length === 1
      ? t("vpn.status.one", { name: vpnDisplayName(profiles, list[0].name) })
      : t("vpn.status.many", { count: list.length });

  const disconnect = (name: string) => {
    disconnectVpn(name).catch((e: unknown) =>
      notify.error(t("vpn.status.stopFailed", { name: vpnDisplayName(profiles, name) }), {
        description: String(e),
      }),
    );
  };

  return (
    <DropdownMenu>
      <SimpleTooltip label={t("vpn.status.tooltip")} side="top">
        <DropdownMenuTrigger asChild>
          <Button
            type="button"
            flat
            variant="quiet"
            className="h-auto gap-1.5 px-1 py-0.5 text-2xs font-normal text-foreground"
          >
            <Waypoints className={cn("h-3 w-3", !allUp && "text-warning")} />
            <span className="max-w-[10rem] truncate">{label}</span>
            <ChevronUp className="h-3 w-3 opacity-60" />
          </Button>
        </DropdownMenuTrigger>
      </SimpleTooltip>
      <DropdownMenuContent side="top" align="start" className="w-72">
        <DropdownMenuLabel>{t("vpn.status.title")}</DropdownMenuLabel>
        {list.map((session) => (
          <div
            key={session.name}
            className="flex items-center gap-2 px-2 py-1.5 text-xs"
          >
            <span className={cn("h-1.5 w-1.5 shrink-0 rounded-full", dotClass(session))} />
            <div className="min-w-0 flex-1">
              <div className="truncate text-foreground">
                {vpnDisplayName(profiles, session.name)}
              </div>
              <div className="truncate text-2xs text-muted-foreground">
                {session.state === "up"
                  ? t("vpn.status.upWith", { ip: session.ip })
                  : t(`vpn.state.${session.state}`)}
              </div>
            </div>
            <IconButton
              icon={Unplug}
              label={t("vpn.status.disconnect")}
              onClick={() => disconnect(session.name)}
            />
          </div>
        ))}
        <p className="px-2 pb-1.5 pt-0.5 text-2xs leading-snug text-muted-foreground">
          {t("vpn.status.footnote")}
        </p>
      </DropdownMenuContent>
    </DropdownMenu>
  );
}
