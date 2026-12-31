import "@testing-library/jest-dom/vitest";

// jsdom does not implement PointerEvent out of the box; polyfill cleanly for drag tests.
if (typeof window !== "undefined" && typeof window.PointerEvent === "undefined") {
  class PolyfillPointerEvent extends MouseEvent {
    pointerId: number;
    pointerType: string;
    constructor(type: string, params: PointerEventInit = {}) {
      super(type, params);
      this.pointerId = params.pointerId ?? 1;
      this.pointerType = params.pointerType ?? "mouse";
    }
  }
  (window as unknown as { PointerEvent: typeof PolyfillPointerEvent }).PointerEvent =
    PolyfillPointerEvent;
}
