import { beforeEach, describe, expect, it } from "vitest";
import { pendingVpnChallenge, useVpnSessions } from "./vpnSessions";

describe("useVpnSessions", () => {
  beforeEach(() => useVpnSessions.setState({ sessions: {} }));

  it("keys sessions the way the backend does and drops one that went down", () => {
    const { apply } = useVpnSessions.getState();
    expect(apply({ name: "Office", state: "connecting" })).toBeUndefined();
    const previous = apply({ name: " office ", state: "up", ip: "10.8.0.6" });
    expect(previous?.state).toBe("connecting");
    expect(Object.keys(useVpnSessions.getState().sessions)).toEqual(["office"]);
    apply({ name: "Office", state: "down", reason: { kind: "stopped" } });
    expect(useVpnSessions.getState().sessions).toEqual({});
  });

  it("seeds only what no event has reported, and never a session that is down", () => {
    const { apply, seed } = useVpnSessions.getState();
    apply({ name: "Office", state: "reconnecting", reason: "timeout" });
    seed([
      { name: "Office", state: "up", ip: "10.8.0.6" },
      { name: "Lab", state: "up", ip: "10.9.0.2" },
      { name: "Old", state: "down", reason: { kind: "stopped" } },
    ]);
    const sessions = useVpnSessions.getState().sessions;
    expect(sessions.office.state).toBe("reconnecting");
    expect(sessions.lab.state).toBe("up");
    expect(sessions.old).toBeUndefined();
  });

  it("finds the session waiting on a code", () => {
    const { apply } = useVpnSessions.getState();
    apply({ name: "Lab", state: "up", ip: "10.9.0.2" });
    expect(pendingVpnChallenge(useVpnSessions.getState().sessions)).toBeUndefined();
    apply({
      name: "Office",
      state: "needs_response",
      challenge_id: 7,
      prompt: "Code",
      echo: true,
    });
    expect(pendingVpnChallenge(useVpnSessions.getState().sessions)?.challenge_id).toBe(7);
  });
});
