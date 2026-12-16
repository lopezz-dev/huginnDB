// @vitest-environment jsdom
import { act, render, renderHook } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";

import { useDiscardGuard, useReportDirty } from "./discardGuard";
import { useConfirmRequest } from "@/stores/dialogs/confirmRequest";

/** Answer whatever `ConfirmHost` would be showing. */
async function answer(value: boolean) {
  await act(async () => {
    useConfirmRequest.getState().resolve(value);
  });
}

beforeEach(() => {
  useConfirmRequest.setState({ current: null, queue: [] });
});

describe("useDiscardGuard", () => {
  it("closes a clean form straight away, without asking", () => {
    const onOpenChange = vi.fn();
    const { result } = renderHook(() => useDiscardGuard(false, onOpenChange));
    act(() => result.current.onOpenChange(false));
    expect(onOpenChange).toHaveBeenCalledWith(false);
    expect(useConfirmRequest.getState().current).toBeNull();
  });

  it("asks before closing a dirty form, and stays open on Keep editing", async () => {
    const onOpenChange = vi.fn();
    const { result } = renderHook(() => useDiscardGuard(true, onOpenChange));
    act(() => result.current.requestClose());
    expect(useConfirmRequest.getState().current?.tone).toBe("discard");
    await answer(false);
    expect(onOpenChange).not.toHaveBeenCalled();
  });

  it("closes a dirty form once the user chooses Discard", async () => {
    const onOpenChange = vi.fn();
    const { result } = renderHook(() => useDiscardGuard(true, onOpenChange));
    act(() => result.current.onOpenChange(false));
    await answer(true);
    expect(onOpenChange).toHaveBeenCalledWith(false);
  });

  it("lets opening through untouched", () => {
    const onOpenChange = vi.fn();
    const { result } = renderHook(() => useDiscardGuard(true, onOpenChange));
    act(() => result.current.onOpenChange(true));
    expect(onOpenChange).toHaveBeenCalledWith(true);
    expect(useConfirmRequest.getState().current).toBeNull();
  });

  it("asks once however many times the scrim is clicked", async () => {
    const { result } = renderHook(() => useDiscardGuard(true, vi.fn()));
    act(() => {
      result.current.requestClose();
      result.current.requestClose();
    });
    expect(useConfirmRequest.getState().queue).toHaveLength(0);
    await answer(false);
    // …and asks again on the next gesture once that question is answered.
    act(() => result.current.requestClose());
    expect(useConfirmRequest.getState().current).not.toBeNull();
  });

  it("reads dirtiness when asked, not when it rendered", () => {
    const onOpenChange = vi.fn();
    const { result, rerender } = renderHook(
      ({ dirty }) => useDiscardGuard(dirty, onOpenChange),
      { initialProps: { dirty: true } },
    );
    const close = result.current.requestClose;
    rerender({ dirty: false });
    // Same identity across renders, so memoised children are not invalidated…
    expect(result.current.requestClose).toBe(close);
    // …and the stale reference still sees the form is clean now.
    act(() => close());
    expect(onOpenChange).toHaveBeenCalledWith(false);
  });

  it("guards an in-dialog action the same way", async () => {
    const action = vi.fn();
    const { result } = renderHook(() => useDiscardGuard(true, vi.fn()));
    act(() => result.current.guard(action));
    expect(action).not.toHaveBeenCalled();
    await answer(true);
    expect(action).toHaveBeenCalledOnce();
  });

  it("counts a nested section that reports itself dirty", async () => {
    const onOpenChange = vi.fn();
    const { result } = renderHook(() => useDiscardGuard(false, onOpenChange));
    function Section({ dirty }: { dirty: boolean }) {
      useReportDirty(dirty);
      return null;
    }
    const { Scope } = result.current;
    const view = render(
      <Scope>
        <Section dirty />
      </Scope>,
    );
    act(() => result.current.requestClose());
    expect(useConfirmRequest.getState().current).not.toBeNull();
    await answer(false);

    // A section that unmounts (or goes clean) stops counting.
    view.unmount();
    act(() => result.current.requestClose());
    expect(useConfirmRequest.getState().current).toBeNull();
    expect(onOpenChange).toHaveBeenCalledWith(false);
  });
});
