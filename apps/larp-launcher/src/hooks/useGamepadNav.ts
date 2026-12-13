import { useEffect } from "react";

export interface GamepadNavOptions {
  /** D4 / Carbon H7 gate: polling is fully paused while the game runs. */
  gameRunning: boolean;
  onPrevPage: () => void;
  onNextPage: () => void;
  onBack: () => void;
}

const FOCUSABLE =
  'button:not(:disabled), [href], input:not(:disabled), select:not(:disabled), textarea:not(:disabled), [tabindex]:not([tabindex="-1"])';

function focusables(): HTMLElement[] {
  const els = Array.from(document.querySelectorAll<HTMLElement>(FOCUSABLE));
  return els.filter((el) => {
    const r = el.getClientRects();
    if (!r.length) return false;
    const st = window.getComputedStyle(el);
    return st.visibility !== "hidden" && st.display !== "none";
  });
}

function moveFocus(dir: 1 | -1) {
  const list = focusables();
  if (!list.length) return;
  const idx = list.indexOf(document.activeElement as HTMLElement);
  const next =
    idx === -1
      ? dir === 1
        ? list[0]
        : list[list.length - 1]
      : list[(idx + dir + list.length) % list.length];
  next?.focus();
}

/**
 * Web Gamepad navigation.
 *
 * CRITICAL (Carbon H7): polling is paused completely whenever
 * `gameRunning === true` or the launcher document does not have focus, so
 * in-game controller input never drives the launcher in the background.
 * The rAF loop itself is stopped in those states (cancelled, not merely
 * ignored) and restarted on window focus / game exit.
 *
 * Controls: D-pad / left stick navigate, A activates, B back/close,
 * LB/RB switch pages.
 */
export function useGamepadNav(opts: GamepadNavOptions) {
  const { gameRunning, onPrevPage, onNextPage, onBack } = opts;

  useEffect(() => {
    let raf = 0;
    let running = false;
    let prevButtons: boolean[] = [];
    let prevAxisDir = "";

    const poll = () => {
      if (!running) return;
      raf = requestAnimationFrame(poll);
      // H7 gate (in addition to loop stop): never read pads while paused.
      if (gameRunning || !document.hasFocus()) return;

      const pads = navigator.getGamepads ? navigator.getGamepads() : [];
      const gp = Array.from(pads).find((p) => p && p.connected) ?? null;
      if (!gp) return;

      const pressed = gp.buttons.map((b) => b.pressed);
      const edge = (i: number) => pressed[i] === true && prevButtons[i] !== true;

      if (edge(14) || edge(12)) moveFocus(-1); // D-pad Left / Up
      if (edge(15) || edge(13)) moveFocus(1); // D-pad Right / Down

      const ax = gp.axes[0] ?? 0;
      const ay = gp.axes[1] ?? 0;
      let axisDir = "";
      if (Math.abs(ay) > 0.6) axisDir = ay < 0 ? "up" : "down";
      else if (Math.abs(ax) > 0.6) axisDir = ax < 0 ? "left" : "right";
      if (axisDir && axisDir !== prevAxisDir) {
        moveFocus(axisDir === "up" || axisDir === "left" ? -1 : 1);
      }
      prevAxisDir = axisDir;

      if (edge(0)) {
        // A: activate focused control
        const el = document.activeElement as HTMLElement | null;
        if (el && el !== document.body) {
          if (el instanceof HTMLInputElement || el instanceof HTMLTextAreaElement) {
            el.focus();
          } else {
            el.click();
          }
        } else {
          moveFocus(1);
        }
      }
      if (edge(1)) onBack(); // B: back / close modal
      if (edge(4)) onPrevPage(); // LB
      if (edge(5)) onNextPage(); // RB

      prevButtons = pressed;
    };

    const start = () => {
      if (running) return;
      if (gameRunning || !document.hasFocus()) return; // stay paused (H7)
      running = true;
      raf = requestAnimationFrame(poll);
    };
    const stop = () => {
      running = false;
      if (raf) cancelAnimationFrame(raf);
      raf = 0;
      prevButtons = [];
      prevAxisDir = "";
    };
    const maybeStart = () => {
      if (!gameRunning && document.hasFocus()) start();
      else stop();
    };

    const onFocus = () => maybeStart();
    const onBlur = () => stop();
    const onVis = () => (document.hidden ? stop() : maybeStart());

    window.addEventListener("focus", onFocus);
    window.addEventListener("blur", onBlur);
    document.addEventListener("visibilitychange", onVis);
    maybeStart();

    return () => {
      stop();
      window.removeEventListener("focus", onFocus);
      window.removeEventListener("blur", onBlur);
      document.removeEventListener("visibilitychange", onVis);
    };
  }, [gameRunning, onPrevPage, onNextPage, onBack]);
}
