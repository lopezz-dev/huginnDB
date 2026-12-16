import { act } from "@testing-library/react";
import { beforeEach, describe, expect, it } from "vitest";

import { namesForQuestion, requestCloseTabs } from "@/lib/tabs/closeTabs";
import { hashText, isQueryTabDirty } from "@/lib/tabs/queryBaseline";
import { tabsClosedBy, useTabs } from "@/stores/session/tabs";
import { useTabDirty } from "@/stores/session/tabDirty";
import { useConfirmRequest } from "@/stores/dialogs/confirmRequest";
import type { AppTab } from "@/types";

function tab(id: string, extra: Partial<AppTab> = {}): AppTab {
  return { id, kind: "table", title: id, connectionId: "c1", ...extra };
}

async function answer(value: boolean) {
  await act(async () => {
    useConfirmRequest.getState().resolve(value);
  });
}

beforeEach(() => {
  useTabs.setState({ tabs: [], activeId: null });
  useTabDirty.setState({ dirty: {} });
  useConfirmRequest.setState({ current: null, queue: [] });
});

describe("isQueryTabDirty", () => {
  it("compares the text with the hash it was opened or saved with", () => {
    const saved = { kind: "query" as const, savedHash: hashText("select 1") };
    expect(isQueryTabDirty({ ...saved, query: "select 1" })).toBe(false);
    expect(isQueryTabDirty({ ...saved, query: "select 2" })).toBe(true);
  });

  it("never counts empty text, whatever the baseline", () => {
    expect(
      isQueryTabDirty({ kind: "query", query: "  \n", savedHash: hashText("x") }),
    ).toBe(false);
  });

  it("treats a tab persisted without a baseline as unsaved unless it holds nothing", () => {
    expect(isQueryTabDirty({ kind: "script", query: "db.x.find()" })).toBe(true);
    expect(isQueryTabDirty({ kind: "script", query: "" })).toBe(false);
  });

  it("ignores other kinds — their drafts are reported by their component", () => {
    expect(isQueryTabDirty({ kind: "table", query: "anything" })).toBe(false);
  });
});

describe("the tabs store records the baseline", () => {
  it("a query tab opens saved as whatever it opened with", () => {
    const id = useTabs.getState().open({
      kind: "query",
      title: "q",
      connectionId: "c1",
      query: "select 1",
    });
    const opened = useTabs.getState().tabs.find((t) => t.id === id)!;
    expect(isQueryTabDirty(opened)).toBe(false);
    useTabs.getState().updateQuery(id, "select 2");
    expect(isQueryTabDirty(useTabs.getState().tabs[0])).toBe(true);
    useTabs.getState().markSaved(id, "select 2");
    expect(isQueryTabDirty(useTabs.getState().tabs[0])).toBe(false);
  });
});

describe("tabsClosedBy", () => {
  it("names exactly what the store drops, pinned tabs spared", () => {
    useTabs.getState().replaceAll(
      [tab("a"), tab("b", { pinned: true }), tab("c"), tab("d")],
      "a",
    );
    const s = useTabs.getState();
    expect(tabsClosedBy(s, "others", "c").map((t) => t.id)).toEqual(["a", "d"]);
    expect(tabsClosedBy(s, "toRight", "b").map((t) => t.id)).toEqual(["c", "d"]);
    expect(tabsClosedBy(s, "all").map((t) => t.id)).toEqual(["a", "c", "d"]);
  });
});

describe("requestCloseTabs", () => {
  it("closes clean tabs without asking", async () => {
    useTabs.getState().replaceAll([tab("a"), tab("b")], "a");
    await expect(requestCloseTabs("all")).resolves.toBe(true);
    expect(useTabs.getState().tabs).toEqual([]);
    expect(useConfirmRequest.getState().current).toBeNull();
  });

  it("asks once for every dirty tab a gesture closes, naming them", async () => {
    useTabs.getState().replaceAll(
      [
        tab("a", { title: "orders" }),
        tab("b", { kind: "query", title: "draft.sql", query: "select 9" }),
        tab("c"),
      ],
      "a",
    );
    useTabDirty.getState().report("a", "test", true);
    const closing = requestCloseTabs("all");
    await act(async () => {});
    const asked = useConfirmRequest.getState().current;
    expect(asked?.tone).toBe("discard");
    expect(asked?.message).toContain("orders");
    expect(asked?.message).toContain("draft.sql");
    expect(useConfirmRequest.getState().queue).toHaveLength(0);
    await answer(false);
    await expect(closing).resolves.toBe(false);
    expect(useTabs.getState().tabs).toHaveLength(3);
  });

  it("closes them on Discard and forgets their flags", async () => {
    useTabs.getState().replaceAll([tab("a"), tab("b")], "a");
    useTabDirty.getState().report("a", "test", true);
    const closing = requestCloseTabs("one", "a");
    await act(async () => {});
    await answer(true);
    await expect(closing).resolves.toBe(true);
    expect(useTabs.getState().tabs.map((t) => t.id)).toEqual(["b"]);
    expect(useTabDirty.getState().dirty).toEqual({});
  });

  it("keeps a tab dirty while any of its sources says so", () => {
    const { report } = useTabDirty.getState();
    report("a", "sideEditor", true);
    report("a", "draftRow", true);
    report("a", "sideEditor", false);
    expect(useTabDirty.getState().dirty).toEqual({ a: { draftRow: true } });
    report("a", "draftRow", false);
    expect(useTabDirty.getState().dirty).toEqual({});
  });

  it("does not ask about a dirty tab the gesture keeps", async () => {
    useTabs.getState().replaceAll([tab("a"), tab("b")], "a");
    useTabDirty.getState().report("a", "test", true);
    await expect(requestCloseTabs("others", "a")).resolves.toBe(true);
    expect(useTabs.getState().tabs.map((t) => t.id)).toEqual(["a"]);
  });
});

describe("namesForQuestion", () => {
  it("folds tabs that share a name into one entry with a count", () => {
    expect(
      namesForQuestion([
        tab("a", { kind: "query", title: "query.sql" }),
        tab("b", { kind: "query", title: "query.sql" }),
        tab("c", { title: "orders" }),
      ]),
    ).toBe("query.sql (×2), orders");
  });
});
