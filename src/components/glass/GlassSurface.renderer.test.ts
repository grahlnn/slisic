import assert from "node:assert/strict";
import { afterEach, describe, test } from "node:test";
import {
  GlassSurfaceRenderer,
  shouldContinueGlassSurfaceAnimation,
  type GlassSurfaceVariant,
} from "./GlassSurface";

type RafCallback = (time: number) => void;
type ResizeObserverEntryLike = { contentRect: { width: number; height: number } };

function installMockGlassEnvironment(initialRect = { left: 10, top: 20, width: 320, height: 32 }) {
  const originalWindow = globalThis.window;
  const originalDocument = globalThis.document;
  const originalResizeObserver = globalThis.ResizeObserver;

  let nextRafId = 1;
  const rafQueue = new Map<number, RafCallback>();
  let visibilityState: DocumentVisibilityState = "visible";
  let devicePixelRatio = 1;
  const mediaListeners = new Set<() => void>();
  const scrollListeners = new Set<() => void>();
  let resizeCallback: ((entries: ResizeObserverEntryLike[]) => void) | null = null;
  let rectReadCount = 0;
  let drawArraysCount = 0;
  let viewportCalls: Array<[number, number, number, number]> = [];
  let resolutionCalls: Array<[number, number]> = [];
  const canvasListeners = new Map<string, Set<(event: Event) => void>>();
  let currentRect = { ...initialRect };

  class MockResizeObserver {
    constructor(cb: (entries: ResizeObserverEntryLike[]) => void) {
      resizeCallback = cb;
    }
    observe() {}
    disconnect() {}
  }

  const mockGl = {
    VERTEX_SHADER: 1,
    FRAGMENT_SHADER: 2,
    COMPILE_STATUS: 3,
    LINK_STATUS: 4,
    ARRAY_BUFFER: 5,
    STATIC_DRAW: 6,
    FLOAT: 7,
    BLEND: 8,
    SRC_ALPHA: 9,
    ONE_MINUS_SRC_ALPHA: 10,
    COLOR_BUFFER_BIT: 11,
    TRIANGLES: 12,
    createShader: () => ({}),
    shaderSource: () => {},
    compileShader: () => {},
    getShaderParameter: () => true,
    getShaderInfoLog: () => "",
    deleteShader: () => {},
    createProgram: () => ({}),
    attachShader: () => {},
    linkProgram: () => {},
    getProgramParameter: () => true,
    getProgramInfoLog: () => "",
    deleteProgram: () => {},
    createBuffer: () => ({}),
    deleteBuffer: () => {},
    useProgram: () => {},
    bindBuffer: () => {},
    bufferData: () => {},
    getAttribLocation: () => 0,
    enableVertexAttribArray: () => {},
    vertexAttribPointer: () => {},
    getUniformLocation: (_program: unknown, name: string) => ({ name }),
    enable: () => {},
    blendFunc: () => {},
    isContextLost: () => false,
    viewport: (x: number, y: number, w: number, h: number) => {
      viewportCalls.push([x, y, w, h]);
    },
    uniform1f: () => {},
    uniform2f: (location: { name?: string }, x: number, y: number) => {
      if (location?.name === "u_resolution") {
        resolutionCalls.push([x, y]);
      }
    },
    clearColor: () => {},
    clear: () => {},
    drawArrays: () => {
      drawArraysCount += 1;
    },
  };

  let createdCanvas: {
    width: number;
    height: number;
    className: string;
    isConnected: boolean;
  } | null = null;

  const mockDocument = {
    get visibilityState() {
      return visibilityState;
    },
    createElement: (tag: string) => {
      assert.equal(tag, "canvas");
      const canvas = {
        width: 0,
        height: 0,
        className: "",
        isConnected: false,
        getContext: () => mockGl,
        addEventListener: (type: string, listener: (event: Event) => void) => {
          const set = canvasListeners.get(type) ?? new Set();
          set.add(listener);
          canvasListeners.set(type, set);
        },
        removeEventListener: (type: string, listener: (event: Event) => void) => {
          canvasListeners.get(type)?.delete(listener);
        },
        remove: () => {
          canvas.isConnected = false;
        },
      };
      createdCanvas = canvas;
      return canvas;
    },
  };

  const mockWindow = {
    get devicePixelRatio() {
      return devicePixelRatio;
    },
    requestAnimationFrame: (cb: RafCallback) => {
      const id = nextRafId++;
      rafQueue.set(id, cb);
      return id;
    },
    cancelAnimationFrame: (id: number) => {
      rafQueue.delete(id);
    },
    addEventListener: (type: string, listener: () => void) => {
      if (type === "scroll") {
        scrollListeners.add(listener);
      }
    },
    removeEventListener: (type: string, listener: () => void) => {
      if (type === "scroll") {
        scrollListeners.delete(listener);
      }
    },
    matchMedia: () => ({
      matches: true,
      addEventListener: (_type: string, listener: () => void) => {
        mediaListeners.add(listener);
      },
      removeEventListener: (_type: string, listener: () => void) => {
        mediaListeners.delete(listener);
      },
    }),
  };

  Object.defineProperty(globalThis, "window", {
    configurable: true,
    value: mockWindow,
  });
  Object.defineProperty(globalThis, "document", {
    configurable: true,
    value: mockDocument,
  });
  Object.defineProperty(globalThis, "ResizeObserver", {
    configurable: true,
    value: MockResizeObserver,
  });

  function createTarget(variant: GlassSurfaceVariant, readTheme: () => number) {
    const host = {
      appendChild: (node: { isConnected: boolean }) => {
        node.isConnected = true;
        return node;
      },
    } as unknown as HTMLElement;

    const element = {
      getBoundingClientRect: () => {
        rectReadCount += 1;
        return {
          left: currentRect.left,
          top: currentRect.top,
          right: currentRect.left + currentRect.width,
          bottom: currentRect.top + currentRect.height,
          width: currentRect.width,
          height: currentRect.height,
          x: currentRect.left,
          y: currentRect.top,
          toJSON: () => ({}),
        };
      },
    } as unknown as HTMLElement;

    return {
      element,
      host,
      readTheme,
      variant,
    };
  }

  return {
    createTarget,
    get canvas() {
      return createdCanvas;
    },
    flushFrame(nowMs: number) {
      const entries = [...rafQueue.entries()];
      rafQueue.clear();
      for (const [, cb] of entries) {
        cb(nowMs);
      }
      return entries.length;
    },
    get pendingRafCount() {
      return rafQueue.size;
    },
    get rectReadCount() {
      return rectReadCount;
    },
    resetRectReadCount() {
      rectReadCount = 0;
    },
    get drawArraysCount() {
      return drawArraysCount;
    },
    get viewportCalls() {
      return viewportCalls;
    },
    get resolutionCalls() {
      return resolutionCalls;
    },
    setRect(next: { left: number; top: number; width: number; height: number }) {
      currentRect = { ...next };
    },
    triggerResize(width: number, height: number) {
      currentRect.width = width;
      currentRect.height = height;
      resizeCallback?.([{ contentRect: { width, height } }]);
    },
    triggerScroll() {
      for (const listener of Array.from(scrollListeners)) {
        listener();
      }
    },
    triggerDevicePixelRatioChange(nextRatio: number) {
      devicePixelRatio = nextRatio;
      for (const listener of Array.from(mediaListeners)) {
        listener();
      }
    },
    dispatchCanvasEvent(type: string) {
      const event = new Event(type, { cancelable: true });
      for (const listener of canvasListeners.get(type) ?? []) {
        listener(event);
      }
    },
    restore() {
      Object.defineProperty(globalThis, "window", {
        configurable: true,
        value: originalWindow,
      });
      Object.defineProperty(globalThis, "document", {
        configurable: true,
        value: originalDocument,
      });
      Object.defineProperty(globalThis, "ResizeObserver", {
        configurable: true,
        value: originalResizeObserver,
      });
    },
  };
}

let activeCleanup: (() => void) | null = null;

afterEach(() => {
  activeCleanup?.();
  activeCleanup = null;
});

describe("GlassSurfaceRenderer lifecycle", () => {
  test("shouldContinueGlassSurfaceAnimation stops titlebar once settled and keeps active buttons running", () => {
    assert.equal(
      shouldContinueGlassSurfaceAnimation({
        activation: 1,
        pressed: 0,
        targetActivation: 1,
        targetPressed: 0,
        targetTheme: 0,
        theme: 0,
        variant: "titlebar",
      }),
      false,
    );
    assert.equal(
      shouldContinueGlassSurfaceAnimation({
        activation: 1,
        pressed: 0,
        targetActivation: 1,
        targetPressed: 0,
        targetTheme: 1,
        theme: 0.2,
        variant: "titlebar",
      }),
      true,
    );
    assert.equal(
      shouldContinueGlassSurfaceAnimation({
        activation: 0.5,
        pressed: 0,
        targetActivation: 1,
        targetPressed: 0,
        targetTheme: 0,
        theme: 0,
        variant: "button",
      }),
      true,
    );
    assert.equal(
      shouldContinueGlassSurfaceAnimation({
        activation: 0.004,
        pressed: 0,
        targetActivation: 0,
        targetPressed: 0,
        targetTheme: 0,
        theme: 0,
        variant: "button",
      }),
      false,
    );
  });

  test("titlebar stops scheduling requestAnimationFrame after initial paint and never calls getBoundingClientRect inside render()", () => {
    const env = installMockGlassEnvironment();
    activeCleanup = env.restore;

    const renderer = new GlassSurfaceRenderer(env.createTarget("titlebar", () => 0));

    assert.equal(env.rectReadCount, 1, "initial setup reads bounds once");
    assert.equal(env.pendingRafCount, 1, "initial setup schedules one paint frame");

    env.resetRectReadCount();
    const ran = env.flushFrame(16);

    assert.equal(ran, 1);
    assert.equal(env.drawArraysCount, 1);
    assert.equal(
      env.rectReadCount,
      0,
      "render() must never call getBoundingClientRect() (no per-frame resize)",
    );
    assert.equal(
      env.pendingRafCount,
      0,
      "titlebar must not keep shouldContinue permanently true when idle",
    );

    renderer.destroy();
  });

  test("resizes from ResizeObserverEntry.contentRect without forcing layout and wakes to repaint", () => {
    const env = installMockGlassEnvironment();
    activeCleanup = env.restore;

    const renderer = new GlassSurfaceRenderer(env.createTarget("titlebar", () => 0));
    env.flushFrame(16);
    assert.equal(env.pendingRafCount, 0);

    env.resetRectReadCount();
    env.triggerResize(640, 32);

    assert.equal(
      env.rectReadCount,
      0,
      "ResizeObserver callback uses contentRect without calling getBoundingClientRect()",
    );
    assert.equal(env.canvas?.width, 640);
    assert.equal(env.canvas?.height, 32);
    assert.deepEqual(env.viewportCalls.at(-1), [0, 0, 640, 32]);
    assert.deepEqual(env.resolutionCalls.at(-1), [640, 32]);
    assert.equal(env.pendingRafCount, 1);

    env.flushFrame(32);
    assert.equal(env.drawArraysCount, 2);
    assert.equal(env.pendingRafCount, 0);

    renderer.destroy();
  });

  test("wakes titlebar on theme change, animates to convergence, and stops", () => {
    const env = installMockGlassEnvironment();
    activeCleanup = env.restore;

    let theme = 0;
    const renderer = new GlassSurfaceRenderer(env.createTarget("titlebar", () => theme));
    env.flushFrame(16);
    assert.equal(env.pendingRafCount, 0);

    theme = 1;
    renderer.wake();
    assert.equal(env.pendingRafCount, 1);

    let frames = 0;
    while (env.pendingRafCount > 0 && frames < 120) {
      env.flushFrame(32 + frames * 16);
      frames += 1;
    }

    assert.equal(env.pendingRafCount, 0, "titlebar stops once theme converges within 0.005");
    assert.equal(frames > 1, true);
    assert.equal(frames < 120, true);

    renderer.destroy();
  });

  test("caches target bounding rect for setPointer and invalidates on scroll and resize", () => {
    const env = installMockGlassEnvironment({ left: 100, top: 50, width: 120, height: 40 });
    activeCleanup = env.restore;

    const target = env.createTarget("button", () => 0);
    const renderer = new GlassSurfaceRenderer(target);
    env.flushFrame(16);
    env.resetRectReadCount();

    // Repeated attachTarget for the same target + setPointer should use cached rect (0 layout reads)
    renderer.attachTarget(target);
    renderer.setPointer(110, 60);
    renderer.attachTarget(target);
    renderer.setPointer(140, 70);
    renderer.setPointer(180, 75);
    assert.equal(
      env.rectReadCount,
      0,
      "repeated pointer moves on same target reuse cached bounding rect",
    );

    // Scroll invalidates cache so next setPointer refreshes once
    env.triggerScroll();
    renderer.setPointer(150, 65);
    renderer.setPointer(160, 65);
    assert.equal(
      env.rectReadCount,
      1,
      "scroll invalidates cache once; subsequent move reuses cache",
    );

    // ResizeObserver invalidates cache without forcing immediate layout read
    env.resetRectReadCount();
    env.triggerResize(160, 40);
    assert.equal(env.rectReadCount, 0, "ResizeObserver invalidates cache without synchronous read");
    renderer.setPointer(170, 65);
    renderer.setPointer(180, 65);
    assert.equal(env.rectReadCount, 1, "first pointer move after resize refreshes cache once");

    renderer.destroy();
  });

  test("button variant animates while hovered and stops once unhover settles", () => {
    const env = installMockGlassEnvironment();
    activeCleanup = env.restore;

    const renderer = new GlassSurfaceRenderer(env.createTarget("button", () => 0));
    env.flushFrame(16);
    assert.equal(env.pendingRafCount, 0);

    renderer.setInteraction(true);
    env.flushFrame(32);
    assert.equal(env.pendingRafCount, 1, "active button hover keeps rendering");

    renderer.setInteraction(false);
    let frames = 0;
    while (env.pendingRafCount > 0 && frames < 120) {
      env.flushFrame(48 + frames * 16);
      frames += 1;
    }
    assert.equal(env.pendingRafCount, 0, "button stops rendering after unhover settles");

    renderer.destroy();
  });

  test("handles WebGL context loss and restoration by resizing and repainting", () => {
    const env = installMockGlassEnvironment();
    activeCleanup = env.restore;

    const renderer = new GlassSurfaceRenderer(env.createTarget("titlebar", () => 0));
    env.flushFrame(16);
    const drawsBeforeLoss = env.drawArraysCount;

    env.dispatchCanvasEvent("webglcontextlost");
    renderer.wake();
    assert.equal(env.pendingRafCount, 0);

    env.dispatchCanvasEvent("webglcontextrestored");
    assert.equal(env.pendingRafCount, 1);
    env.flushFrame(32);
    assert.equal(env.drawArraysCount, drawsBeforeLoss + 1);
    assert.equal(env.pendingRafCount, 0);

    renderer.destroy();
  });
});
