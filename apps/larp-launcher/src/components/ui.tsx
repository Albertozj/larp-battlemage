import type { ReactNode } from "react";
import { Lock, X } from "lucide-react";
import { useLauncher } from "../context";
import type { SettingDto, StartDto } from "../ipc-contract";
import { humanizeKey } from "../lib/format";

export function Card({
  title,
  subtitle,
  right,
  children,
  className = "",
}: {
  title?: ReactNode;
  subtitle?: ReactNode;
  right?: ReactNode;
  children: ReactNode;
  className?: string;
}) {
  return (
    <section className={`l-card p-4 ${className}`}>
      {(title || right) && (
        <div className="flex items-start justify-between gap-3 mb-3">
          <div className="min-w-0">
            {title && <h3 className="font-bold text-[15px] leading-tight">{title}</h3>}
            {subtitle && (
              <p className="text-xs mt-0.5" style={{ color: "var(--text-muted)" }}>
                {subtitle}
              </p>
            )}
          </div>
          {right && <div className="flex items-center gap-2 flex-none flex-wrap justify-end">{right}</div>}
        </div>
      )}
      {children}
    </section>
  );
}

export function Modal({
  title,
  children,
  onClose,
  wide = false,
}: {
  title: string;
  children: ReactNode;
  onClose: () => void;
  wide?: boolean;
}) {
  return (
    <div
      className="fixed inset-0 z-50 flex items-center justify-center p-4"
      style={{ background: "rgba(0,0,0,0.62)" }}
      role="dialog"
      aria-modal="true"
      aria-label={title}
      onMouseDown={(e) => {
        if (e.target === e.currentTarget) onClose();
      }}
    >
      <div
        className={`l-card w-full ${wide ? "max-w-3xl" : "max-w-lg"} max-h-[86vh] flex flex-col p-5`}
        style={{ background: "var(--bg-card)", boxShadow: "var(--shadow)" }}
      >
        <div className="flex items-center justify-between gap-3 mb-3">
          <h2 className="font-bold text-lg">{title}</h2>
          <button type="button" className="l-btn l-btn-ghost !px-2" onClick={onClose} aria-label="Close">
            <X size={18} />
          </button>
        </div>
        <div className="overflow-y-auto min-h-0">{children}</div>
      </div>
    </div>
  );
}

export function WhenPill({ setting }: { setting: SettingDto }) {
  const w = setting.when;
  if (w.kind === "now") return <span className="l-badge l-pill-now">Now</span>;
  if (w.kind === "reset") return <span className="l-badge l-pill-reset">Reset</span>;
  return (
    <span className="l-badge l-pill-start" title={w.reason}>
      Start
    </span>
  );
}

export function RowShell({
  id,
  label,
  about,
  modified,
  children,
  highlight,
}: {
  id?: string;
  label: string;
  about?: string;
  modified?: boolean;
  children: ReactNode;
  highlight?: boolean;
}) {
  return (
    <div
      id={id}
      className={`flex items-start justify-between gap-4 py-2.5 border-b last:border-b-0 ${highlight ? "l-flash rounded px-1" : ""}`}
      style={{ borderColor: "var(--border)" }}
    >
      <div className="min-w-0">
        <div className="flex items-center gap-2 flex-wrap">
          <span className="font-semibold text-[13px]">{label}</span>
          {modified && (
            <span
              className="l-dot"
              style={{ background: "var(--warn)" }}
              title="Modified from default"
              aria-label="Modified from default"
            />
          )}
        </div>
        {about && (
          <p className="text-xs mt-0.5 leading-snug" style={{ color: "var(--text-muted)" }}>
            {about}
          </p>
        )}
      </div>
      <div className="flex items-center gap-2 flex-none flex-wrap justify-end">{children}</div>
    </div>
  );
}

/** Choice select for a schema setting, with modified dot / When pill /
 *  no-reader lock / env indicator / inline Recommended chip. */
export function SettingControl({ setting }: { setting: SettingDto }) {
  const ctx = useLauncher();
  const current = ctx.currentValue(setting.key) ?? setting.defaultValue ?? "";
  const def = ctx.settingDefault(setting);
  const modified = ctx.isModified(setting.key, def);
  const rec = ctx.recommendedMap[setting.key];
  const recDiffers = rec !== undefined && rec !== current;
  const hasChoices = setting.choices.length > 0;

  return (
    <RowShell
      id={`setting-${setting.key}`}
      label={setting.label || humanizeKey(setting.key)}
      about={setting.about}
      modified={modified}
      highlight={ctx.highlightKey === setting.key}
    >
      <WhenPill setting={setting} />
      {setting.noReader && (
        <span className="l-badge" style={{ color: "var(--danger)", borderColor: "var(--danger)" }} title="The game doesn't read this setting">
          <Lock size={11} /> The game doesn't read this setting
        </span>
      )}
      {setting.env && (
        <span
          className="l-badge tnum"
          style={{ color: "var(--text-faint)", opacity: 0.75 }}
          title={`Env override: ${setting.env}`}
        >
          {setting.env}
        </span>
      )}
      {recDiffers && (
        <button
          type="button"
          className="l-badge"
          style={{ color: "var(--accent-2)", borderColor: "var(--accent)", background: "transparent", cursor: ctx.disabled ? "not-allowed" : "pointer" }}
          disabled={ctx.disabled}
          onClick={() => void ctx.applyRecommendedKey(setting.key)}
          title={`Recommended: ${rec || "default"} — click Apply`}
        >
          Recommended: {rec || "default"} [Apply]
        </button>
      )}
      {hasChoices ? (
        <select
          className="l-select min-w-[170px]"
          value={current}
          disabled={ctx.disabled}
          aria-label={setting.label}
          onChange={(e) => void ctx.setSettingValue(setting, e.target.value)}
        >
          {setting.choices.map((c) => (
            <option key={`${setting.key}:${c.text}`} value={c.text}>
              {c.text}
            </option>
          ))}
          {current && !setting.choices.some((c) => c.text === current) && (
            <option value={current}>{current}</option>
          )}
        </select>
      ) : (
        <input
          className="l-input min-w-[200px] tnum"
          value={current}
          disabled={ctx.disabled}
          aria-label={setting.label}
          onChange={(e) => void ctx.setSettingValue(setting, e.target.value)}
        />
      )}
    </RowShell>
  );
}

/** Choice select for a STARTS entry (menu_style.ini or controls.ini store). */
export function StartControl({ start }: { start: StartDto }) {
  const ctx = useLauncher();
  const current = ctx.currentValue(start.key) ?? start.defaultValue ?? "";
  const modified = ctx.isModified(start.key, start.defaultValue);
  const rec = ctx.recommendedMap[start.key];
  const recDiffers = rec !== undefined && rec !== current;

  return (
    <RowShell
      id={`start-${start.key}`}
      label={humanizeKey(start.key)}
      modified={modified}
      highlight={ctx.highlightKey === start.key}
    >
      {start.first && (
        <span className="l-badge tnum" style={{ color: "var(--text-faint)", opacity: 0.75 }} title={start.first}>
          {start.first}
        </span>
      )}
      {recDiffers && (
        <button
          type="button"
          className="l-badge"
          style={{ color: "var(--accent-2)", borderColor: "var(--accent)", background: "transparent", cursor: ctx.disabled ? "not-allowed" : "pointer" }}
          disabled={ctx.disabled}
          onClick={() => void ctx.applyRecommendedKey(start.key)}
          title={`Recommended: ${rec || "default"} — click Apply`}
        >
          Recommended: {rec || "default"} [Apply]
        </button>
      )}
      <select
        className="l-select min-w-[170px]"
        value={current}
        disabled={ctx.disabled}
        aria-label={humanizeKey(start.key)}
        onChange={(e) => void ctx.setStartValue(start, e.target.value)}
      >
        {start.values.map((v) => (
          <option key={`${start.key}:${v.value}`} value={v.value}>
            {ctx.t(v.labelKey) !== v.labelKey ? ctx.t(v.labelKey) : v.value || "(default)"}
          </option>
        ))}
        {current && !start.values.some((v) => v.value === current) && (
          <option value={current}>{current}</option>
        )}
      </select>
    </RowShell>
  );
}

export function EmptyNote({ children }: { children: ReactNode }) {
  return (
    <p className="text-sm py-3" style={{ color: "var(--text-muted)" }}>
      {children}
    </p>
  );
}
