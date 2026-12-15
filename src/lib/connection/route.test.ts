import { describe, expect, it } from "vitest";
import { initialRoute } from "./route";
import type { SshTunnel } from "@/types";

const tunnel: SshTunnel = {
  host: "bastion",
  port: 22,
  username: "me",
  auth: { kind: "password" },
  local_port: 0,
  host_key_policy: "accept-new",
};

describe("initialRoute", () => {
  it("opens a profile saved with a tunnel on the SSH route", () => {
    expect(initialRoute({ ssh_tunnel: tunnel })).toBe("ssh");
  });

  it("opens a profile naming a VPN on the VPN route", () => {
    expect(initialRoute({ vpn: "Office" })).toBe("vpn");
  });

  it("treats no tunnel and no VPN, or a blank VPN name, as direct", () => {
    expect(initialRoute({})).toBe("direct");
    expect(initialRoute({ ssh_tunnel: null, vpn: null })).toBe("direct");
    expect(initialRoute({ vpn: "  " })).toBe("direct");
  });

  it("keeps the tunnel for a profile that somehow has both", () => {
    expect(initialRoute({ ssh_tunnel: tunnel, vpn: "Office" })).toBe("ssh");
  });
});
