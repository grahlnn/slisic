import assert from "node:assert/strict";
import { afterEach, describe, test } from "node:test";
import {
  AUDIO_SHADER_SETTLE_EPSILON,
  type AudioShaderRenderFrame,
} from "./AudioShaderBackground.model";
import { AudioShaderRenderer } from "./AudioShaderBackground";
import {
  clearAudioVisualizationFrame,
  commitAudioVisualizationFrame,
  readAudioVisualizationSnapshot,
  subscribeAudioVisualizationStore,
} from "@/src/flow/audioVisualization/store";

type RafCallback = (time: number) => void;
type ResizeObserverEntryLike = { contentRect: { width: number; height: number } };

function createFrame(overrides: Partial<AudioShaderRenderFrame> = {}): AudioShaderRenderFrame {
  return {
    activity: 0,
    accentGesture: 0,
    bendGesture: 0,
    brightTransient: 0,
    canonicalMusicId: null,
    densityPulse: 0,
    dynamics: 0.24,
    energy: 0.18,
    focusGesture: 0,
    flowGesture: 0,
    instantEnergy: 0,
    presence: 0.18,
    progress: 0,
    reactiveAudioActive: false,
    sizePulse: 0,
    speedPulse: 0,
    timeSeconds: 1,
    travelGesture: 0,
    ...overrides,
  };
}

function installMockBrowserEnvironment(initialRect = { width: 800, height: 600 }) {
  const originalWindow = globalThis.window;
  const originalDocument = globalThis.document;
  const originalResizeObserver = globalThis.ResizeObserver;

  let nextRafId = 1;
  const rafQueue = new Map<number, RafCallback>();
  let rafScheduledCount = 0;
  let visibilityState: DocumentVisibilityState = "visible";
  let devicePixelRatio = 1;
  const mediaListeners = new Set<() => void>();
  let resizeCallback: ((entries: ResizeObserverEntryLike[]) => void) | null = null;
  let rectReadCount = 0;
  let drawArraysCount = 0;
  let viewportCalls: Array<[number, number, number, number]> = [];
  let resolutionCalls: Array<[number, number]> = [];
  const canvasListeners = new Map<string, Set<(event: Event) => void>>();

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
    uniform3f: () => {},
    clearColor: () => {},
    clear: () => {},
    drawArrays: () => {
      drawArraysCount += 1;
    },
  };

  const mockCanvas = {
    width: 0,
    height: 0,
    getContext: () => mockGl,
    getBoundingClientRect: () => {
      rectReadCount += 1;
      return {
        left: 0,
        top: 0,
        right: initialRect.width,
        bottom: initialRect.height,
        width: initialRect.width,
        height: initialRect.height,
        x: 0,
        y: 0,
        toJSON: () => ({}),
      };
    },
    addEventListener: (type: string, listener: (event: Event) => void) => {
      const set = canvasListeners.get(type) ?? new Set();
      set.add(listener);
      canvasListeners.set(type, set);
    },
    removeEventListener: (type: string, listener: (event: Event) => void) => {
      canvasListeners.get(type)?.delete(listener);
    },
  } as unknown as HTMLCanvasElement;

  const mockWindow = {
    get devicePixelRatio() {
      return devicePixelRatio;
    },
    requestAnimationFrame: (cb: RafCallback) => {
      rafScheduledCount += 1;
      const id = nextRafId++;
      rafQueue.set(id, cb);
      return id;
    },
    cancelAnimationFrame: (id: number) => {
      rafQueue.delete(id);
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

  const mockDocument = {
    get visibilityState() {
      return visibilityState;
    },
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

  return {
    canvas: mockCanvas,
    flushFrame(nowMs = 16) {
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
    get rafScheduledCount() {
      return rafScheduledCount;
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
    triggerResize(width: number, height: number) {
      resizeCallback?.([{ contentRect: { width, height } }]);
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
    setVisibility(next: DocumentVisibilityState) {
      visibilityState = next;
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
  clearAudioVisualizationFrame();
});

describe("AudioShaderRenderer lifecycle", () => {
  test("stops scheduling requestAnimationFrame when idle and never calls getBoundingClientRect inside render()", () => {
    const env = installMockBrowserEnvironment();
    activeCleanup = env.restore;

    const renderer = new AudioShaderRenderer(
      env.canvas,
      () => createFrame({ reactiveAudioActive: false }),
      () => "light",
    );

    assert.equal(env.rectReadCount, 1, "initial setup reads canvas bounds once");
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
      "idle renderer must stop scheduling requestAnimationFrame after initial paint",
    );

    renderer.destroy();
  });

  test("resizes from ResizeObserverEntry.contentRect without forcing layout and wakes to repaint", () => {
    const env = installMockBrowserEnvironment();
    activeCleanup = env.restore;

    const renderer = new AudioShaderRenderer(
      env.canvas,
      () => createFrame({ reactiveAudioActive: false }),
      () => "dark",
    );
    env.flushFrame(16);
    assert.equal(env.pendingRafCount, 0);

    env.resetRectReadCount();
    env.triggerResize(1024, 768);

    assert.equal(
      env.rectReadCount,
      0,
      "ResizeObserver callback should use contentRect without calling getBoundingClientRect()",
    );
    assert.equal(env.canvas.width, 1024);
    assert.equal(env.canvas.height, 768);
    assert.deepEqual(env.viewportCalls.at(-1), [0, 0, 1024, 768]);
    assert.deepEqual(env.resolutionCalls.at(-1), [1024, 768]);
    assert.equal(env.pendingRafCount, 1, "resize must wake renderer to repaint cleared buffer");

    env.flushFrame(32);
    assert.equal(env.drawArraysCount, 2);
    assert.equal(env.pendingRafCount, 0, "renderer returns to idle after repaint");

    renderer.destroy();
  });

  test("updates backing dimensions and wakes on devicePixelRatio changes", () => {
    const env = installMockBrowserEnvironment({ width: 600, height: 400 });
    activeCleanup = env.restore;

    const renderer = new AudioShaderRenderer(
      env.canvas,
      () => createFrame({ reactiveAudioActive: false }),
      () => "light",
    );
    env.flushFrame(16);
    env.resetRectReadCount();

    env.triggerDevicePixelRatioChange(2);

    assert.equal(env.rectReadCount, 0, "DPR change reuses cached CSS size without layout read");
    assert.equal(env.canvas.width, 900);
    assert.equal(env.canvas.height, 600);
    assert.equal(env.pendingRafCount, 1);

    env.flushFrame(32);
    assert.equal(env.pendingRafCount, 0);

    renderer.destroy();
  });

  test("continues animating while audio is active and settles back to idle after playback stops", () => {
    const env = installMockBrowserEnvironment();
    activeCleanup = env.restore;

    let timeSeconds = 1;
    let active = true;
    const renderer = new AudioShaderRenderer(
      env.canvas,
      () => {
        timeSeconds += 0.1;
        return createFrame({
          brightTransient: active ? 0.9 : 0,
          canonicalMusicId: "track:1",
          instantEnergy: active ? 0.95 : 0,
          reactiveAudioActive: active,
          timeSeconds,
        });
      },
      () => "dark",
    );

    env.flushFrame(16);
    assert.equal(env.pendingRafCount, 1, "active playback keeps scheduling frames");

    env.flushFrame(116);
    assert.equal(env.pendingRafCount, 1);

    active = false;
    let settledAfterFrames = 0;
    while (env.pendingRafCount > 0 && settledAfterFrames < 400) {
      env.flushFrame(116 + settledAfterFrames * 100);
      settledAfterFrames += 1;
    }

    assert.equal(
      env.pendingRafCount,
      0,
      `renderer must stop once gestures decay within ${AUDIO_SHADER_SETTLE_EPSILON}`,
    );
    assert.equal(
      settledAfterFrames > 1,
      true,
      "gestures decay across multiple frames before idling",
    );
    assert.equal(settledAfterFrames < 400, true, "gestures settle within bounded frames");

    renderer.destroy();
  });

  test("handles WebGL context loss and restoration by resizing and repainting", () => {
    const env = installMockBrowserEnvironment();
    activeCleanup = env.restore;

    const renderer = new AudioShaderRenderer(
      env.canvas,
      () => createFrame({ reactiveAudioActive: false }),
      () => "light",
    );
    env.flushFrame(16);
    const drawsBeforeLoss = env.drawArraysCount;

    env.dispatchCanvasEvent("webglcontextlost");
    renderer.wake();
    assert.equal(env.pendingRafCount, 0, "wake is ignored while context is lost");

    env.dispatchCanvasEvent("webglcontextrestored");
    assert.equal(env.pendingRafCount, 1, "context restore schedules a repaint");
    env.flushFrame(32);
    assert.equal(env.drawArraysCount, drawsBeforeLoss + 1);
    assert.equal(env.pendingRafCount, 0);

    renderer.destroy();
  });

  test("audio visualization store subscription notifies external subscribers directly", () => {
    let notifications = 0;
    const unsubscribe = subscribeAudioVisualizationStore(() => {
      notifications += 1;
    });

    commitAudioVisualizationFrame({
      canonical_music_id: "track:99",
      current_position_ms: 500,
      dynamics: 0.4,
      file_path: "",
      loudness_energy: 0.6,
      music_name: "Demo",
      music_url: "https://example.com/demo",
      paused: false,
      playing: true,
      playlist_name: "List",
      presence: 0.5,
      range_end_ms: 2_000,
      range_progress: 0.25,
      range_start_ms: 0,
      session_generation: 1,
    });

    assert.equal(notifications >= 1, true);
    assert.equal(readAudioVisualizationSnapshot().frame?.canonical_music_id, "track:99");

    clearAudioVisualizationFrame();
    assert.equal(readAudioVisualizationSnapshot().frame, null);

    unsubscribe();
  });

  test("draws static frames without scheduling rAF or reading layout during resize when reducedMotion is enabled", () => {
    const env = installMockBrowserEnvironment();
    activeCleanup = env.restore;

    let reducedMotion = true;
    const renderer = new AudioShaderRenderer(
      env.canvas,
      () => createFrame({ reactiveAudioActive: true, instantEnergy: 0.9 }),
      () => "dark",
      () => reducedMotion,
    );

    assert.equal(env.pendingRafCount, 0, "reducedMotion must not schedule requestAnimationFrame");
    assert.equal(env.drawArraysCount, 1, "reducedMotion draws an initial static frame");

    env.resetRectReadCount();
    env.triggerResize(960, 540);
    assert.equal(env.rectReadCount, 0, "resize in reducedMotion uses contentRect without layout");
    assert.equal(env.pendingRafCount, 0);
    assert.equal(env.drawArraysCount, 2, "resize in reducedMotion repaints static frame");

    renderer.renderStaticFrame();
    assert.equal(env.pendingRafCount, 0);
    assert.equal(env.drawArraysCount, 3, "theme static frame repaints without rAF");

    reducedMotion = false;
    renderer.syncMotionPreference(false);
    assert.equal(env.pendingRafCount, 1, "disabling reducedMotion resumes on-demand animation");

    renderer.destroy();
  });
});
