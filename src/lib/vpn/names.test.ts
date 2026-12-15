import { describe, expect, it } from "vitest";
import {
  connectionsUsingVpn,
  findVpnProfile,
  vpnCredentialsMissing,
  vpnNameKey,
} from "./names";
import { profileNameFromPath, uniqueProfileName } from "./importProfile";
import type { ConnectionProfile, VpnProfileInfo } from "@/types";

const profile = (over: Partial<VpnProfileInfo> = {}): VpnProfileInfo => ({
  id: "1",
  name: "Office",
  remote: "vpn.example.com:1194",
  needsUserPass: true,
  username: "me",
  hasPassword: true,
  importedAt: "2026-12-15T00:00:00Z",
  ...over,
});

const connection = (over: Partial<ConnectionProfile>): ConnectionProfile =>
  ({
    id: "c",
    name: "db",
    driver: "postgres",
    host: "10.0.0.5",
    port: 5432,
    database: "app",
    username: "app",
    ssl: false,
    ...over,
  }) as ConnectionProfile;

describe("vpn names", () => {
  it("matches names the way the backend's name_key does", () => {
    expect(vpnNameKey("  Office ")).toBe("office");
    expect(findVpnProfile([profile()], " office")?.id).toBe("1");
    expect(findVpnProfile([profile()], "Home")).toBeUndefined();
    expect(findVpnProfile([profile()], null)).toBeUndefined();
  });

  it("splits the connections using a VPN by whether they can be edited", () => {
    const { editable, fromOrigin } = connectionsUsingVpn(
      [
        connection({ id: "a", vpn: "office" }),
        connection({ id: "b", vpn: "Office", origin_id: "o1" }),
        connection({ id: "c", vpn: "Home" }),
        connection({ id: "d" }),
      ],
      "OFFICE",
    );
    expect(editable.map((c) => c.id)).toEqual(["a"]);
    expect(fromOrigin.map((c) => c.id)).toEqual(["b"]);
  });

  it("asks for credentials only when a username profile lacks them", () => {
    expect(vpnCredentialsMissing(profile())).toBe(false);
    expect(vpnCredentialsMissing(profile({ hasPassword: false }))).toBe(true);
    expect(vpnCredentialsMissing(profile({ username: null }))).toBe(true);
    expect(
      vpnCredentialsMissing(
        profile({ needsUserPass: false, hasPassword: false, username: null }),
      ),
    ).toBe(false);
  });
});

describe("importing a profile", () => {
  it("names it after the file", () => {
    expect(profileNameFromPath("C:\\vpn\\Office.ovpn")).toBe("Office");
    expect(profileNameFromPath("/home/me/client.conf")).toBe("client");
    expect(profileNameFromPath("/tmp/.ovpn")).toBe("VPN");
  });

  it("makes the name unique, ignoring case and spaces", () => {
    expect(uniqueProfileName("Office", [])).toBe("Office");
    expect(uniqueProfileName("Office", [" office"])).toBe("Office (2)");
    expect(uniqueProfileName("Office", ["Office", "office (2)"])).toBe("Office (3)");
  });
});
