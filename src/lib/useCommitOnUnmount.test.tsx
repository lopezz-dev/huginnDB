// @vitest-environment jsdom
import { renderHook } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";

import { useCommitOnUnmount } from "./useCommitOnUnmount";

describe("useCommitOnUnmount", () => {
  it("runs the latest commit on unmount, not the first render's", () => {
    const first = vi.fn();
    const latest = vi.fn();
    const { rerender, unmount } = renderHook(
      ({ commit }) => useCommitOnUnmount(commit),
      { initialProps: { commit: first } },
    );
    rerender({ commit: latest });
    expect(latest).not.toHaveBeenCalled();
    unmount();
    expect(first).not.toHaveBeenCalled();
    expect(latest).toHaveBeenCalledOnce();
  });
});
