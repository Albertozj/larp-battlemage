import { useEffect, useMemo, useRef, useState } from "react";
import { AlertTriangle, MousePointerClick } from "lucide-react";
import { useLauncher } from "../context";
import { errText, humanizeKey } from "../lib/format";
import { Card, RowShell, SegmentedControl, StartControl } from "../components/ui";

type BindContext = "on-foot" | "driving" | "aircraft";

interface BindingAction {
  /** Canonical controls.ini key read/written by `crates/larp-hle/src/modules/gameinput/mouse.rs`. */
  key: string;
  /** Optional Darner/pad aliases accepted by `mouse.rs::build_bindings` (checked before `key`). */
  aliases?: string[];
  label: string;
  padButton: string;
  context: BindContext;
  modernDef: string;
  classicDef: string;
}

const CONTEXT_META: Record<BindContext, { title: string; subtitle: string }> = {
  "on-foot": {
    title: "On-Foot & General",
    subtitle: "Movement, combat, camera, menus, and D-pad controls.",
  },
  driving: {
    title: "Driving",
    subtitle: "Vehicle-only overrides active while behind the wheel.",
  },
  aircraft: {
    title: "Aircraft",
    subtitle: "Pilot-seat overrides active while flying.",
  },
};

/**
 * Engine-verified `controls.ini` bindings (`crates/larp-hle/src/modules/gameinput/mouse.rs`).
 * Note: Legacy INI keys `sprint`/`jump`/`reload`/`crouch` map to Xbox pad buttons A/X/B/LS
 * (`push_bind(&["a", "sprint"], A)`, `push_bind(&["x", "jump"], X)`, `push_bind(&["ls", "crouch"], LS)`).
 */
const BINDINGS: BindingAction[] = [
  { key: "move_up", aliases: ["moveup"], label: "Move forward / Gas", padButton: "LS Up", context: "on-foot", modernDef: "W", classicDef: "W" },
  { key: "move_down", aliases: ["movedown"], label: "Move backward / Brake", padButton: "LS Down", context: "on-foot", modernDef: "S", classicDef: "S" },
  { key: "move_left", aliases: ["moveleft"], label: "Strafe left / Steer left", padButton: "LS Left", context: "on-foot", modernDef: "A", classicDef: "A" },
  { key: "move_right", aliases: ["moveright"], label: "Strafe right / Steer right", padButton: "LS Right", context: "on-foot", modernDef: "D", classicDef: "D" },
  { key: "sprint", aliases: ["a"], label: "Jump / Confirm (A)", padButton: "Xbox A", context: "on-foot", modernDef: "Shift", classicDef: "Space" },
  { key: "jump", aliases: ["x"], label: "Melee (X)", padButton: "Xbox X", context: "on-foot", modernDef: "Space", classicDef: "B" },
  { key: "reload", aliases: ["b"], label: "Reload / Crouch / Back (B)", padButton: "Xbox B", context: "on-foot", modernDef: "R", classicDef: "Ctrl" },
  { key: "enter_vehicle", aliases: ["y"], label: "Enter / Hijack (Y)", padButton: "Xbox Y", context: "on-foot", modernDef: "F", classicDef: "F, E" },
  { key: "interact", label: "Interact (D-pad Right)", padButton: "D-pad Right", context: "on-foot", modernDef: "E", classicDef: "none" },
  { key: "weapon_wheel", aliases: ["lb"], label: "Weapon wheel (LB)", padButton: "Xbox LB", context: "on-foot", modernDef: "Tab", classicDef: "Tab" },
  { key: "cover", aliases: ["rb"], label: "Cover / Next inventory (RB)", padButton: "Xbox RB", context: "on-foot", modernDef: "Q", classicDef: "Q, Mouse3" },
  { key: "crouch", aliases: ["ls"], label: "Sprint / Horn (LS)", padButton: "Xbox LS", context: "on-foot", modernDef: "Ctrl", classicDef: "Shift" },
  { key: "look_behind", aliases: ["rs"], label: "Look behind (RS)", padButton: "Xbox RS", context: "on-foot", modernDef: "C", classicDef: "C" },
  { key: "focus", label: "Focus / Special (LS+RS)", padButton: "LS + RS", context: "on-foot", modernDef: "CapsLock", classicDef: "CapsLock" },
  { key: "menu", aliases: ["start"], label: "Pause / Menu (Start)", padButton: "Start", context: "on-foot", modernDef: "Esc", classicDef: "Esc" },
  { key: "view", aliases: ["back", "select"], label: "Camera / View (Back)", padButton: "Back", context: "on-foot", modernDef: "V", classicDef: "V, M" },
  { key: "dpad_up", aliases: ["dpadup"], label: "D-pad Up (Phone)", padButton: "D-pad Up", context: "on-foot", modernDef: "Up", classicDef: "Up, T" },
  { key: "dpad_down", aliases: ["dpaddown"], label: "D-pad Down", padButton: "D-pad Down", context: "on-foot", modernDef: "Down", classicDef: "Down" },
  { key: "dpad_left", aliases: ["dpadleft"], label: "D-pad Left", padButton: "D-pad Left", context: "on-foot", modernDef: "Left", classicDef: "Left" },
  { key: "dpad_right", aliases: ["dpadright"], label: "D-pad Right", padButton: "D-pad Right", context: "on-foot", modernDef: "Right", classicDef: "Right" },
  { key: "shoot_key", aliases: ["rt"], label: "Shoot fallback (RT)", padButton: "Xbox RT", context: "on-foot", modernDef: "X", classicDef: "X" },
  { key: "aim_key", aliases: ["lt"], label: "Aim fallback (LT)", padButton: "Xbox LT", context: "on-foot", modernDef: "Z", classicDef: "Z" },
  { key: "walk", label: "Walk (hold)", padButton: "Slow walk", context: "on-foot", modernDef: "none", classicDef: "G" },
  { key: "handbrake", label: "Driving handbrake (A)", padButton: "Vehicle A", context: "driving", modernDef: "Space", classicDef: "Space" },
  { key: "horn", label: "Horn (in vehicle)", padButton: "Vehicle LS", context: "driving", modernDef: "none", classicDef: "G" },
  { key: "radio_wheel", label: "Radio / Vehicle menu", padButton: "Vehicle D-pad Left", context: "driving", modernDef: "none", classicDef: "Q" },
  { key: "headlights", label: "Headlights (in vehicle)", padButton: "Vehicle X", context: "driving", modernDef: "none", classicDef: "H" },
  { key: "flight_fire", aliases: ["flightfire"], label: "Aircraft: fire (RB)", padButton: "Pilot RB", context: "aircraft", modernDef: "none", classicDef: "Space, Num0" },
  { key: "flight_gear", aliases: ["flightgear"], label: "Aircraft: landing gear (L3)", padButton: "Pilot LS", context: "aircraft", modernDef: "none", classicDef: "G" },
];

const RESERVED_ENGINE_HOTKEYS: Record<string, string> = {
  F7: "First-person camera toggle",
  F9: "Performance overlay",
  F10: "In-game settings menu",
};

const NUMERIC_SCALARS: { key: string; label: string; hint: string }[] = [
  { key: "ads_sensitivity", label: "ADS sensitivity", hint: "Aim-down-sights sensitivity multiplier (default 1.0)" },
  { key: "walk_scale", label: "Walk scale", hint: "Left-stick length while Walk is held (default 0.4)" },
  { key: "stick_drag_range", label: "Stick drag range", hint: "Mouse travel range for stick-drag puzzles" },
];

function codeToBinding(e: KeyboardEvent): string | null {
  const code = e.code;
  if (code.startsWith("Key")) return code.slice(3);
  if (code.startsWith("Digit")) return code.slice(5);
  if (code.startsWith("Numpad")) {
    const rest = code.slice(6);
    if (/^\d$/.test(rest)) return `Num${rest}`;
    if (rest === "Add") return "NumAdd";
    if (rest === "Subtract") return "NumSubtract";
    if (rest === "Multiply") return "NumMultiply";
    if (rest === "Divide") return "NumDivide";
    if (rest === "Decimal") return "Num.";
    if (rest === "Enter") return "Enter";
    return rest;
  }
  const map: Record<string, string> = {
    Space: "Space",
    ShiftLeft: "Shift",
    ShiftRight: "Shift",
    ControlLeft: "Ctrl",
    ControlRight: "Ctrl",
    AltLeft: "Alt",
    AltRight: "Alt",
    Tab: "Tab",
    Enter: "Enter",
    NumpadEnter: "Enter",
    CapsLock: "CapsLock",
    ArrowUp: "Up",
    ArrowDown: "Down",
    ArrowLeft: "Left",
    ArrowRight: "Right",
    Insert: "Insert",
    Delete: "Delete",
    Home: "Home",
    End: "End",
    PageUp: "PageUp",
    PageDown: "PageDown",
    Minus: "Minus",
    Equal: "Equals",
    Comma: "Comma",
    Period: "Period",
    Slash: "Slash",
    Semicolon: "Semicolon",
    BracketLeft: "[",
    BracketRight: "]",
    Backslash: "Backslash",
    Backquote: "Grave",
    Quote: "Quote",
  };
  if (map[code]) return map[code];
  if (code.startsWith("F") && /^F\d{1,2}$/.test(code)) return code;
  return e.key && e.key.length === 1 ? e.key.toUpperCase() : null;
}

function splitTokens(raw: string): string[] {
  return raw
    .split(",")
    .map((s) => s.trim().toLowerCase())
    .filter((s) => s.length > 0 && s !== "none" && s !== "unbound");
}

function isBoolOn(val: string | undefined): boolean {
  const s = (val ?? "0").trim().toLowerCase();
  return s === "1" || s === "true" || s === "on" || s === "yes";
}

export default function ControlsPage() {
  const ctx = useLauncher();
  const [capturing, setCapturing] = useState<string | null>(null);
  const captureRef = useRef<string | null>(null);
  captureRef.current = capturing;

  const starts = ctx.schema?.starts ?? [];
  const startByKey = (k: string) => starts.find((s) => s.key === k);

  const padKeys = [
    "controls",
    "prompts",
    "ds_triggers",
    "ds_trigger_strength",
    "ds_lightbar",
    "ds_haptics",
    "haptics_gain",
  ];

  const profile = (ctx.currentValue("profile") ?? "classic").trim().toLowerCase();
  const isClassic = profile === "classic";

  const readBinding = (b: BindingAction): { value: string; writeKey: string; def: string } => {
    const def = isClassic ? b.classicDef : b.modernDef;
    const controls = ctx.snap?.controls;
    if (controls) {
      // Match `mouse.rs::build_bindings` lookup order: aliases first, then canonical key.
      for (const alias of b.aliases ?? []) {
        if (controls[alias] !== undefined) {
          return { value: controls[alias], writeKey: alias, def };
        }
      }
      if (controls[b.key] !== undefined) {
        return { value: controls[b.key], writeKey: b.key, def };
      }
    }
    return { value: def, writeKey: b.key, def };
  };

  /** Duplicate-key detection strictly scoped per gameplay context (`on-foot`, `driving`, `aircraft`). */
  const duplicateConflicts = useMemo(() => {
    const conflicts = new Map<string, string[]>();
    const contexts: BindContext[] = ["on-foot", "driving", "aircraft"];

    for (const context of contexts) {
      const tokenOwners = new Map<string, BindingAction[]>();
      for (const b of BINDINGS) {
        if (b.context !== context) continue;
        const raw = (() => {
          const controls = ctx.snap?.controls;
          if (controls) {
            for (const alias of b.aliases ?? []) {
              if (controls[alias] !== undefined) return controls[alias];
            }
            if (controls[b.key] !== undefined) return controls[b.key];
          }
          return isClassic ? b.classicDef : b.modernDef;
        })();

        for (const tok of splitTokens(raw)) {
          const list = tokenOwners.get(tok) ?? [];
          list.push(b);
          tokenOwners.set(tok, list);
        }
      }

      for (const owners of tokenOwners.values()) {
        if (owners.length < 2) continue;
        for (const owner of owners) {
          const others = owners.filter((o) => o.key !== owner.key).map((o) => o.label);
          const prev = conflicts.get(owner.key) ?? [];
          for (const lbl of others) {
            if (!prev.includes(lbl)) prev.push(lbl);
          }
          conflicts.set(owner.key, prev);
        }
      }
    }
    return conflicts;
  }, [ctx.snap, isClassic]);

  const bindControlKey = (writeKey: string, value: string, actionLabel = "Bind") => {
    void ctx
      .patch({ controls: { [writeKey]: value, profile: "custom" } })
      .catch((err) => ctx.notify(`${actionLabel} failed: ${errText(err)}`));
  };

  useEffect(() => {
    if (!capturing) return;
    const targetBinding = BINDINGS.find((b) => b.key === capturing);
    const writeKey = targetBinding ? readBinding(targetBinding).writeKey : capturing;

    const onKey = (e: KeyboardEvent) => {
      e.preventDefault();
      e.stopPropagation();
      const key = captureRef.current;
      setCapturing(null);
      if (!key) return;
      if (e.key === "Escape") return;
      if (e.key === "Backspace" || e.key === "Delete") {
        bindControlKey(writeKey, "none", "Clear binding");
        return;
      }
      const name = codeToBinding(e);
      if (name) {
        const reserved = RESERVED_ENGINE_HOTKEYS[name.toUpperCase()];
        if (reserved) {
          ctx.notify(
            `${name.toUpperCase()} is reserved by the engine (${reserved}) and cannot be bound.`
          );
          return;
        }
        bindControlKey(writeKey, name, "Bind");
      }
    };
    const onMouse = (e: MouseEvent) => {
      if (!captureRef.current) return;
      // Allow clicking explicit quick-action buttons (Bind Esc / Bind Backspace) without capturing Mouse1.
      if ((e.target as HTMLElement | null)?.closest?.("[data-capture-action]")) {
        return;
      }
      e.preventDefault();
      e.stopPropagation();
      const key = captureRef.current;
      setCapturing(null);
      if (!key) return;
      if (e.button >= 0 && e.button <= 4) {
        bindControlKey(writeKey, `Mouse${e.button + 1}`, "Bind");
      }
    };
    const t = window.setTimeout(() => {
      window.addEventListener("keydown", onKey, true);
      window.addEventListener("mousedown", onMouse, true);
    }, 0);
    return () => {
      window.clearTimeout(t);
      window.removeEventListener("keydown", onKey, true);
      window.removeEventListener("mousedown", onMouse, true);
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [capturing, ctx]);

  const scalarStarts = ["sensitivity", "invert_y", "wheel_invert", "vehicle_auto_center"].filter((k) => startByKey(k));

  return (
    <div className="flex flex-col gap-4">
      <Card title="Input Profile" subtitle="Keyboard and mouse layout preset saved to controls.ini.">
        <RowShell
          id="control-profile"
          label="Profile"
          about="Choose Classic PC, Modern PC, or customize individual bindings below."
        >
          <SegmentedControl
            options={[
              { value: "classic", label: "Classic PC" },
              { value: "modern", label: "Modern PC" },
              { value: "custom", label: "Custom" },
            ]}
            value={profile === "modern" || profile === "custom" ? profile : "classic"}
            disabled={ctx.disabled}
            ariaLabel="Input profile"
            onChange={(v) =>
              void ctx.applyControlsProfile(v as "classic" | "modern" | "custom")
            }
          />
        </RowShell>
      </Card>

      <Card title="Mouse & Driving" subtitle="Mouse look sensitivity, vehicle steering, and combat shortcuts.">
        {scalarStarts.map((k) => {
          const s = startByKey(k);
          return s ? <StartControl key={k} start={s} /> : null;
        })}
        <ToggleControlRow
          controlKey="keyboard_driving"
          label="Keyboard driving"
          about="Drive vehicles with WASD and Space handbrake instead of mouse triggers."
        />
        <ToggleControlRow
          controlKey="lmb_melee"
          label="LMB melee"
          about="On foot and unarmed, Left Mouse Button also performs melee (X)."
        />
        <ToggleControlRow
          controlKey="flight_mouse"
          label="Flight mouse"
          about="Allow mouse steering while flying in the pilot seat."
        />
        {NUMERIC_SCALARS.map((s) => (
          <ScalarRow key={s.key} scalarKey={s.key} label={s.label} hint={s.hint} />
        ))}
      </Card>

      <Card title="Controller & DualSense" subtitle="Gamepad detection, on-screen button prompts, and DualSense triggers, lightbar, and haptics.">
        {padKeys.map((k) => {
          const s = startByKey(k);
          return s ? <StartControl key={k} start={s} /> : null;
        })}
      </Card>

      <Card
        title="Keybindings"
        subtitle="Click a binding, then press any key or mouse button (Mouse1–Mouse5). Esc cancels, Backspace/Delete clears to none."
        right={
          capturing ? (
            <span className="l-badge" style={{ color: "var(--warn)", borderColor: "var(--warn)" }}>
              Listening for {BINDINGS.find((b) => b.key === capturing)?.label ?? humanizeKey(capturing)}… Esc to cancel
            </span>
          ) : undefined
        }
      >
        {(["on-foot", "driving", "aircraft"] as BindContext[]).map((context) => {
          const items = BINDINGS.filter((b) => b.context === context);
          const meta = CONTEXT_META[context];
          return (
            <div key={context} className="mb-5 last:mb-0">
              <div className="flex items-baseline justify-between gap-2 pb-1.5 mb-1 border-b" style={{ borderColor: "var(--border-strong)" }}>
                <h4 className="text-xs font-bold uppercase tracking-wider" style={{ color: "var(--accent-2)" }}>
                  {meta.title}
                </h4>
                <span className="text-[11px]" style={{ color: "var(--text-faint)" }}>
                  {meta.subtitle}
                </span>
              </div>
              <div className="grid grid-cols-1 lg:grid-cols-2 gap-x-6">
                {items.map((b) => {
                  const { value, writeKey, def } = readBinding(b);
                  const conflictLabels = duplicateConflicts.get(b.key);
                  const isCapturing = capturing === b.key;
                  const iniTooltip = `controls.ini key: ${b.key}${
                    b.aliases?.length ? ` (alias: ${b.aliases.join(", ")})` : ""
                  } → ${b.padButton}`;
                  return (
                    <div
                      key={b.key}
                      id={`control-${b.key}`}
                      className={`flex items-center justify-between gap-3 py-2 border-b ${ctx.highlightKey === b.key ? "l-flash rounded px-1" : ""}`}
                      style={{ borderColor: "var(--border)" }}
                    >
                      <div className="min-w-0">
                        <div className="font-semibold text-[13px] truncate cursor-help" title={iniTooltip}>
                          {b.label}
                        </div>
                        <div className="text-xs tnum" style={{ color: "var(--text-faint)" }} title={iniTooltip}>
                          {b.padButton} · default {def}
                        </div>
                        {conflictLabels && conflictLabels.length > 0 && (
                          <div className="text-xs flex items-center gap-1 mt-0.5" style={{ color: "var(--warn)" }}>
                            <AlertTriangle size={12} className="flex-none" />
                            <span>Duplicate in {meta.title.toLowerCase()} — shares key with {conflictLabels[0]}</span>
                          </div>
                        )}
                      </div>
                      <div className="flex gap-1.5 flex-none items-center flex-wrap justify-end">
                        {isCapturing && (
                          <>
                            <button
                              type="button"
                              data-capture-action="1"
                              className="l-btn !px-2 !min-h-[28px] text-xs"
                              disabled={ctx.disabled}
                              title="Explicitly bind Escape key"
                              onClick={() => {
                                setCapturing(null);
                                bindControlKey(writeKey, "ESC", "Bind");
                              }}
                            >
                              Bind Esc
                            </button>
                            <button
                              type="button"
                              data-capture-action="1"
                              className="l-btn !px-2 !min-h-[28px] text-xs"
                              disabled={ctx.disabled}
                              title="Explicitly bind Backspace key"
                              onClick={() => {
                                setCapturing(null);
                                bindControlKey(writeKey, "BACKSPACE", "Bind");
                              }}
                            >
                              Bind Backspace
                            </button>
                          </>
                        )}
                        <button
                          type="button"
                          data-capture-action={isCapturing ? "1" : undefined}
                          className={`l-btn !min-w-[112px] tnum ${isCapturing ? "l-btn-primary" : ""}`}
                          disabled={ctx.disabled}
                          onClick={() => setCapturing(isCapturing ? null : b.key)}
                          title="Click, then press a key or mouse button"
                        >
                          {isCapturing ? (
                            <>
                              <MousePointerClick size={13} /> Press key…
                            </>
                          ) : (
                            value
                          )}
                        </button>
                        <button
                          type="button"
                          data-capture-action={isCapturing ? "1" : undefined}
                          className="l-btn !min-h-[28px]"
                          disabled={ctx.disabled}
                          title="Clear to none"
                          onClick={() => {
                            if (isCapturing) setCapturing(null);
                            bindControlKey(writeKey, "none", "Clear binding");
                          }}
                        >
                          Clear
                        </button>
                      </div>
                    </div>
                  );
                })}
              </div>
            </div>
          );
        })}
        <p className="text-xs mt-3" style={{ color: "var(--text-muted)" }}>
          Duplicate warnings are checked separately for On-Foot, Driving, and Aircraft contexts so shared keys like{" "}
          <span className="tnum">Space</span> (handbrake / flight fire) do not conflict.
        </p>
      </Card>
    </div>
  );
}

function ToggleControlRow({
  controlKey,
  label,
  about,
}: {
  controlKey: string;
  label: string;
  about: string;
}) {
  const ctx = useLauncher();
  const on = isBoolOn(ctx.currentValue(controlKey));
  return (
    <RowShell
      id={`control-${controlKey}`}
      label={label}
      about={about}
      modified={on}
      highlight={ctx.highlightKey === controlKey}
    >
      <SegmentedControl
        options={[
          { value: "0", label: "Off" },
          { value: "1", label: "On" },
        ]}
        value={on ? "1" : "0"}
        disabled={ctx.disabled}
        ariaLabel={label}
        onChange={(v) => void ctx.setControlValue(controlKey, v)}
      />
    </RowShell>
  );
}

function ScalarRow({
  scalarKey,
  label,
  hint,
}: {
  scalarKey: string;
  label: string;
  hint: string;
}) {
  const ctx = useLauncher();
  const [draft, setDraft] = useState<string | null>(null);
  const value = draft ?? ctx.currentValue(scalarKey) ?? "";
  return (
    <RowShell
      id={`control-${scalarKey}`}
      label={label}
      about={hint}
      modified={ctx.currentValue(scalarKey) !== undefined}
      highlight={ctx.highlightKey === scalarKey}
    >
      <input
        className="l-input min-w-[130px] tnum"
        value={value}
        placeholder="(default)"
        disabled={ctx.disabled}
        aria-label={label}
        onChange={(e) => setDraft(e.target.value)}
        onBlur={() => {
          if (draft !== null && draft !== (ctx.currentValue(scalarKey) ?? "")) {
            void ctx.setControlValue(scalarKey, draft).then(() => setDraft(null));
          }
        }}
        onKeyDown={(e) => {
          if (e.key === "Enter") (e.target as HTMLInputElement).blur();
        }}
      />
    </RowShell>
  );
}
