import { useEffect, useMemo, useRef, useState } from "react";
import { AlertTriangle, Keyboard, MousePointerClick } from "lucide-react";
import { useLauncher } from "../context";
import { errText, humanizeKey } from "../lib/format";
import { Card, RowShell, StartControl } from "../components/ui";

interface BindingAction {
  key: string;
  label: string;
  def: string;
}

/** controls.ini binding keys (real names read by the gameinput module). */
const BINDINGS: BindingAction[] = [
  { key: "move_up", label: "Move forward", def: "W" },
  { key: "move_down", label: "Move back", def: "S" },
  { key: "move_left", label: "Strafe left", def: "A" },
  { key: "move_right", label: "Strafe right", def: "D" },
  { key: "sprint", label: "Jump / Confirm (A)", def: "Shift" },
  { key: "jump", label: "Melee (X)", def: "Space" },
  { key: "reload", label: "Reload / Crouch / Back (B)", def: "R" },
  { key: "enter_vehicle", label: "Enter / Hijack (Y)", def: "F" },
  { key: "interact", label: "Interact (D-pad Right)", def: "E" },
  { key: "weapon_wheel", label: "Weapon wheel (LB)", def: "Tab" },
  { key: "cover", label: "Cover / Next inventory (RB)", def: "Q" },
  { key: "crouch", label: "Sprint / Horn (LS)", def: "Ctrl" },
  { key: "look_behind", label: "Look behind (RS)", def: "C" },
  { key: "focus", label: "Focus / Special (LS+RS)", def: "CapsLock" },
  { key: "menu", label: "Pause / Menu (Start)", def: "Esc" },
  { key: "view", label: "Camera / View (Back)", def: "V" },
  { key: "dpad_up", label: "D-pad Up (Phone)", def: "Up" },
  { key: "dpad_down", label: "D-pad Down", def: "Down" },
  { key: "dpad_left", label: "D-pad Left", def: "Left" },
  { key: "dpad_right", label: "D-pad Right", def: "Right" },
  { key: "shoot_key", label: "Shoot fallback (RT)", def: "X" },
  { key: "aim_key", label: "Aim fallback (LT)", def: "Z" },
  { key: "handbrake", label: "Driving handbrake (A)", def: "Space" },
  { key: "walk", label: "Walk (hold)", def: "none" },
  { key: "horn", label: "Horn (in vehicle)", def: "none" },
  { key: "headlights", label: "Headlights (in vehicle)", def: "none" },
  { key: "flight_fire", label: "Aircraft: fire (RB)", def: "none" },
  { key: "flight_gear", label: "Aircraft: landing gear (L3)", def: "none" },
];

const SCALARS: { key: string; label: string; hint: string }[] = [
  { key: "ads_sensitivity", label: "ADS sensitivity", hint: "Aim-down-sights multiplier (controls.ini)" },
  { key: "walk_scale", label: "Walk scale", hint: "Left-stick shortening while walk is held (default 0.4)" },
  { key: "lmb_melee", label: "LMB melee", hint: "1 = left mouse also produces melee (X)" },
  { key: "stick_drag_range", label: "Stick drag range", hint: "Mouse stick-drag travel range" },
  { key: "flight_mouse", label: "Flight mouse", hint: "Mouse steering in the pilot seat" },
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

export default function ControlsPage() {
  const ctx = useLauncher();
  const [capturing, setCapturing] = useState<string | null>(null);
  const captureRef = useRef<string | null>(null);
  captureRef.current = capturing;

  const starts = ctx.schema?.starts ?? [];
  const startByKey = (k: string) => starts.find((s) => s.key === k);

  const padKeys = ["controls", "prompts", "ds_triggers", "ds_trigger_strength", "ds_lightbar", "ds_haptics", "haptics_gain"];

  const profile = ctx.currentValue("profile") ?? "modern";

  const duplicateOf = useMemo(() => {
    const seen = new Map<string, string>();
    const dups = new Set<string>();
    BINDINGS.forEach((b) => {
      const v = (ctx.currentValue(b.key) ?? b.def).trim().toLowerCase();
      if (!v || v === "none") return;
      const first = seen.get(v);
      if (first) {
        dups.add(b.key);
        dups.add(first);
      } else {
        seen.set(v, b.key);
      }
    });
    return dups;
  }, [ctx.snap, ctx]);

  useEffect(() => {
    if (!capturing) return;
    const onKey = (e: KeyboardEvent) => {
      e.preventDefault();
      e.stopPropagation();
      const key = captureRef.current;
      setCapturing(null);
      if (!key) return;
      if (e.key === "Escape") return; // cancel capture
      if (e.key === "Backspace" || e.key === "Delete") {
        void ctx.setControlValue(key, "none").catch((err) =>
          ctx.notify(`Clear binding failed: ${errText(err)}`)
        );
        return;
      }
      const name = codeToBinding(e);
      if (name) {
        void ctx.setControlValue(key, name).catch((err) =>
          ctx.notify(`Bind failed: ${errText(err)}`)
        );
      }
    };
    const onMouse = (e: MouseEvent) => {
      if (!captureRef.current) return;
      // The click that starts capture targets the bind button itself; ignore button 0 on the arming click by requiring a fresh mousedown after capture is set on a later tick — handled by arming with setTimeout(0) listener attach below.
      e.preventDefault();
      e.stopPropagation();
      const key = captureRef.current;
      setCapturing(null);
      if (!key) return;
      if (e.button >= 0 && e.button <= 4) {
        void ctx.setControlValue(key, `Mouse${e.button + 1}`).catch((err) =>
          ctx.notify(`Bind failed: ${errText(err)}`)
        );
      }
    };
    // Attach on next tick so the arming click doesn't instantly bind Mouse1.
    const t = window.setTimeout(() => {
      window.addEventListener("keydown", onKey, true);
      window.addEventListener("mousedown", onMouse, true);
    }, 0);
    return () => {
      window.clearTimeout(t);
      window.removeEventListener("keydown", onKey, true);
      window.removeEventListener("mousedown", onMouse, true);
    };
  }, [capturing, ctx]);

  const scalarStarts = ["sensitivity", "invert_y", "wheel_invert", "vehicle_auto_center"].filter((k) => startByKey(k));

  return (
    <div className="flex flex-col gap-4">
      <Card title="Input Profile" subtitle="Keyboard/mouse layout profile stored in controls.ini.">
        <RowShell id="control-profile" label="Profile" about="classic / modern PC layouts, or fully custom bindings below.">
          <select
            className="l-select min-w-[180px]"
            value={profile}
            disabled={ctx.disabled}
            aria-label="Input profile"
            onChange={(e) => void ctx.setControlValue("profile", e.target.value)}
          >
            {["classic", "modern", "custom"].map((p) => (
              <option key={p} value={p}>
                {p}
              </option>
            ))}
          </select>
        </RowShell>
      </Card>

      <Card title="Mouse & Driving" subtitle="Scalars saved to controls.ini (start options where the schema defines them).">
        {scalarStarts.map((k) => {
          const s = startByKey(k);
          return s ? <StartControl key={k} start={s} /> : null;
        })}
        <KeyboardDrivingRow />
        {SCALARS.map((s) => (
          <ScalarRow key={s.key} scalarKey={s.key} label={s.label} hint={s.hint} />
        ))}
      </Card>

      <Card title="Pad / DualSense" subtitle="Store::Controls pad prompting and DualSense trigger, lightbar and haptics starts.">
        {padKeys.map((k) => {
          const s = startByKey(k);
          return s ? <StartControl key={k} start={s} /> : null;
        })}
      </Card>

      <Card
        title="Keybindings"
        subtitle="Click a binding, then press a key or mouse button (Mouse1–Mouse5). Esc cancels, Backspace/Delete clears to none."
        right={
          capturing ? (
            <span className="l-badge" style={{ color: "var(--warn)", borderColor: "var(--warn)" }}>
              Listening for {humanizeKey(capturing)}… press a key / Esc to cancel
            </span>
          ) : undefined
        }
      >
        <div className="grid grid-cols-1 lg:grid-cols-2 gap-x-6">
          {BINDINGS.map((b) => {
            const value = ctx.currentValue(b.key) ?? b.def;
            const dup = duplicateOf.has(b.key);
            const isCapturing = capturing === b.key;
            return (
              <div
                key={b.key}
                id={`control-${b.key}`}
                className={`flex items-center justify-between gap-3 py-2 border-b ${ctx.highlightKey === b.key ? "l-flash rounded px-1" : ""}`}
                style={{ borderColor: "var(--border)" }}
              >
                <div className="min-w-0">
                  <div className="font-semibold text-[13px] truncate">{b.label}</div>
                  <div className="text-xs tnum" style={{ color: "var(--text-faint)" }}>
                    {b.key} · default {b.def}
                  </div>
                  {dup && (
                    <div className="text-xs flex items-center gap-1 mt-0.5" style={{ color: "var(--warn)" }}>
                      <AlertTriangle size={12} /> Duplicate key — also bound elsewhere
                    </div>
                  )}
                </div>
                <div className="flex gap-2 flex-none">
                  <button
                    type="button"
                    className={`l-btn !min-w-[110px] tnum ${isCapturing ? "l-btn-primary" : ""}`}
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
                    className="l-btn !min-h-[28px]"
                    disabled={ctx.disabled}
                    title="Clear to none"
                    onClick={() => void ctx.setControlValue(b.key, "none")}
                  >
                    Clear
                  </button>
                </div>
              </div>
            );
          })}
        </div>
        <p className="text-xs mt-3" style={{ color: "var(--text-muted)" }}>
          Bindings write to <span className="tnum">controls.ini</span> (e.g. <span className="tnum">move_up = W</span>).
          Returning an action to its default text also works — the game falls back to built-in defaults.
        </p>
      </Card>
    </div>
  );
}

function KeyboardDrivingRow() {
  const ctx = useLauncher();
  const value = ctx.currentValue("keyboard_driving") ?? "0";
  return (
    <RowShell
      id="control-keyboard_driving"
      label="Keyboard driving"
      about="Drive vehicles with the keyboard (keyboard_driving in controls.ini)."
      modified={value !== "0"}
      highlight={ctx.highlightKey === "keyboard_driving"}
    >
      <select
        className="l-select min-w-[150px]"
        value={value}
        disabled={ctx.disabled}
        aria-label="Keyboard driving"
        onChange={(e) => void ctx.setControlValue("keyboard_driving", e.target.value)}
      >
        <option value="1">On</option>
        <option value="0">Off</option>
      </select>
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
        placeholder="(unset)"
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
