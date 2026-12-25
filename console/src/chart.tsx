import { type KeyboardEvent, type PointerEvent, useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import type { Sample } from "./api";

export type Series = { name: string; color: string; value: (s: Sample) => number };

const WINDOW = 5 * 60_000;
const HEIGHT = 168;
const TOP = 8;
const BOTTOM = 24;

const clock = (t: number, language: string) =>
  new Intl.DateTimeFormat(language, { timeStyle: "medium" }).format(new Date(t));

/** A line over the last five minutes. Zero is always at the bottom. */
export function LiveChart({
  label,
  samples,
  series,
  max,
  format,
}: {
  label: string;
  samples: Sample[];
  series: Series[];
  max: number;
  format: (n: number) => string;
}) {
  const { t, i18n } = useTranslation();
  const box = useRef<HTMLDivElement>(null);
  const [width, setWidth] = useState(0);
  const [picked, setPicked] = useState<number>();
  useEffect(() => {
    const observer = new ResizeObserver(([e]) => setWidth(e!.contentRect.width));
    observer.observe(box.current!);
    return () => observer.disconnect();
  }, []);

  const end = samples.at(-1)!.t;
  const left = 62;
  const right = Math.max(width - 6, left + 1);
  const x = (time: number) => right - ((end - time) / WINDOW) * (right - left);
  const y = (v: number) => TOP + (1 - Math.min(v / max, 1)) * (HEIGHT - TOP - BOTTOM);
  const shown = samples.filter((s) => end - s.t <= WINDOW);
  // Picked by time, so the reading stays on its moment while the chart moves on.
  const at = picked === undefined ? undefined : shown.find((s) => s.t >= picked);

  function point(e: PointerEvent) {
    const px = e.clientX - box.current!.getBoundingClientRect().left;
    const nearest = shown.reduce((a, b) => (Math.abs(x(b.t) - px) < Math.abs(x(a.t) - px) ? b : a));
    setPicked(nearest.t);
  }
  function key(e: KeyboardEvent) {
    const step = { ArrowLeft: -1, ArrowRight: 1 }[e.key];
    if (e.key === "Escape") setPicked(undefined);
    if (!step) return;
    e.preventDefault();
    const i = at ? shown.indexOf(at) : shown.length;
    setPicked(shown[Math.max(0, Math.min(shown.length - 1, i + step))]!.t);
  }

  const path = (s: Series) => shown.map((p, i) => `${i ? "L" : "M"}${x(p.t).toFixed(1)} ${y(s.value(p)).toFixed(1)}`).join("");
  return (
    <div
      ref={box}
      className="relative rounded"
      style={{ height: HEIGHT }}
      tabIndex={0}
      role="group"
      aria-label={label}
      onPointerMove={point}
      onPointerLeave={() => setPicked(undefined)}
      onKeyDown={key}
      onBlur={() => setPicked(undefined)}
    >
      {width > 0 && (
        <svg width={width} height={HEIGHT} aria-hidden className="block">
          {[0, 0.5, 1].map((f) => (
            <g key={f}>
              <line x1={left} x2={right} y1={y(max * f)} y2={y(max * f)} stroke="var(--line)" />
              <text x={left - 8} y={y(max * f) + 4} textAnchor="end" className="fill-soft text-[12px] tabular-nums">
                {format(max * f)}
              </text>
            </g>
          ))}
          {[4, 2, 0].map((m) => (
            <text key={m} x={x(end - m * 60_000)} y={HEIGHT - 6} textAnchor={m ? "middle" : "end"} className="fill-soft text-[12px]">
              {m ? t("dashboard.ago", { count: m }) : t("dashboard.now")}
            </text>
          ))}
          {series.length === 1 && shown.length > 1 && (
            <path d={`${path(series[0]!)}L${x(end)} ${y(0)}L${x(shown[0]!.t)} ${y(0)}Z`} fill={series[0]!.color} opacity={0.1} />
          )}
          {at && <line x1={x(at.t)} x2={x(at.t)} y1={TOP} y2={y(0)} stroke="var(--soft)" />}
          {series.map((s) => (
            <g key={s.name}>
              <path d={path(s)} fill="none" stroke={s.color} strokeWidth={2} strokeLinejoin="round" strokeLinecap="round" />
              <circle cx={x((at ?? shown.at(-1)!).t)} cy={y(s.value(at ?? shown.at(-1)!))} r={4} fill={s.color} stroke="var(--panel)" strokeWidth={2} />
            </g>
          ))}
        </svg>
      )}
      {at && (
        <div
          role="status"
          className="pointer-events-none absolute top-1 z-10 rounded-md border border-line bg-panel px-3 py-2 text-sm whitespace-nowrap shadow-lg"
          style={x(at.t) > width / 2 ? { right: width - x(at.t) + 10 } : { left: x(at.t) + 10 }}
        >
          <p className="text-soft tabular-nums">{clock(at.t, i18n.language)}</p>
          {series.map((s) => (
            <p key={s.name} className="flex items-center gap-2">
              <span className="h-0.5 w-3 rounded" style={{ background: s.color }} />
              <strong className="font-semibold tabular-nums">{format(s.value(at))}</strong>
              <span className="text-soft">{s.name}</span>
            </p>
          ))}
        </div>
      )}
    </div>
  );
}

/** The same figures as text, one row every ten seconds. */
export function LiveTable({ samples, series, format }: { samples: Sample[]; series: Series[]; format: (n: number) => string }) {
  const { t, i18n } = useTranslation();
  const rows = samples.toReversed().filter((_, i) => i % 5 === 0);
  return (
    <div className="overflow-y-auto" style={{ height: HEIGHT }} tabIndex={0}>
      <table className="w-full text-left text-sm tabular-nums">
        <thead className="sticky top-0 bg-panel text-soft">
          <tr>
            <th className="py-1 font-medium">{t("dashboard.time")}</th>
            {series.map((s) => <th key={s.name} className="py-1 text-right font-medium">{s.name}</th>)}
          </tr>
        </thead>
        <tbody className="divide-y divide-line">
          {rows.map((r) => (
            <tr key={r.t}>
              <td className="py-1">{clock(r.t, i18n.language)}</td>
              {series.map((s) => <td key={s.name} className="py-1 text-right">{format(s.value(r))}</td>)}
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  );
}
