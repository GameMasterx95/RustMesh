import { useQuery } from "@tanstack/react-query";
import { type ReactNode, useState } from "react";
import { useTranslation } from "react-i18next";
import { Link } from "react-router";
import { type Dashboard, type Me, type Online, type Project, type Totals, call } from "../api";
import { LiveChart, LiveTable, type Series } from "../chart";
import { bytes, duration, number } from "../i18n";
import { Button, Loadable, Notice, PageHead, ProjectImage } from "../ui";

const ONE = "var(--series-1)";
const TWO = "var(--series-2)";

/** The next 1, 2 or 5 followed by zeros, so that the axis has round numbers. */
function roundUp(n: number, least: number): number {
  const power = 10 ** Math.floor(Math.log10(Math.max(n, least)));
  return [1, 2, 5, 10].map((m) => m * power).find((m) => m >= Math.max(n, least))!;
}

export function DashboardPage({ me }: { me: Me }) {
  const { t } = useTranslation();
  const [tables, setTables] = useState(false);
  const live = useQuery({ queryKey: ["dashboard"], queryFn: () => call<Dashboard>("GET", "/dashboard"), refetchInterval: 2000 });
  const totals = useQuery({ queryKey: ["totals"], queryFn: () => call<Totals>("GET", "/totals"), refetchInterval: 30_000, enabled: !me.node });
  const projects = useQuery({ queryKey: ["projects"], queryFn: () => call<Project[]>("GET", "/projects"), refetchInterval: 30_000, enabled: !me.node });
  const online = useQuery({ queryKey: ["online"], queryFn: () => call<Online>("GET", "/online"), refetchInterval: 2000, enabled: !me.node });
  return (
    <Loadable query={live}>
      {({ machine, samples, database, cache }) => {
        const now = samples.at(-1);
        const full = machine.disk_total ? machine.disk_used / machine.disk_total : 0;
        const problems = [
          !database.ok && t("dashboard.dbDown"),
          !cache.ok && t("dashboard.cacheDown"),
          full > 0.9 && t("dashboard.diskLow"),
        ].filter(Boolean);
        const peak = (...of: ((s: Dashboard["samples"][0]) => number)[]) =>
          Math.max(0, ...samples.flatMap((s) => of.map((f) => f(s))));
        const percent = (n: number) => `${number(n, n > 0 && n < 10 ? 1 : 0)}%`;
        const speed = (n: number) => bytes(n, true);

        const charts: { title: string; hint: string; max: number; format: (n: number) => string; series: Series[] }[] = [
          {
            title: t("dashboard.cpu"),
            hint: t("dashboard.cpuHint", { count: machine.cores }),
            max: 100,
            format: percent,
            series: [
              { name: t("dashboard.server"), color: ONE, value: (s) => s.cpu },
              { name: t("dashboard.self"), color: TWO, value: (s) => s.cpu_self },
            ],
          },
          {
            title: t("dashboard.memory"),
            hint: t("dashboard.memoryHint", { total: bytes(machine.memory_total) }),
            max: machine.memory_total || 1,
            format: (n) => bytes(n),
            series: [
              { name: t("dashboard.server"), color: ONE, value: (s) => s.memory },
              { name: t("dashboard.self"), color: TWO, value: (s) => s.memory_self },
            ],
          },
          {
            title: t("dashboard.network"),
            hint: t("dashboard.networkHint"),
            max: roundUp(peak((s) => s.received, (s) => s.sent), 10_000),
            format: speed,
            series: [
              { name: t("dashboard.download"), color: ONE, value: (s) => s.received },
              { name: t("dashboard.upload"), color: TWO, value: (s) => s.sent },
            ],
          },
          {
            title: t("dashboard.onlineChart"),
            hint: t("dashboard.onlineHint"),
            max: Math.max(roundUp(peak((s) => s.online), 10), 10),
            format: (n) => number(n),
            series: [{ name: t("dashboard.online"), color: ONE, value: (s) => s.online }],
          },
        ];
        return (
          <>
            <PageHead
              title={t("dashboard.title")}
              lead={problems.length ? undefined : t("dashboard.up", { time: duration(machine.uptime_seconds) })}
            >
              <Button onClick={() => setTables(!tables)}>{t(tables ? "dashboard.asCharts" : "dashboard.asTable")}</Button>
            </PageHead>
            {!!problems.length && (
              <div className="mb-5"><Notice>⚠ {t("dashboard.trouble")} {problems.join("; ")}.</Notice></div>
            )}

            <dl className="grid grid-cols-2 gap-px overflow-hidden rounded-lg border border-line bg-line lg:grid-cols-4">
              <Tile name={t("dashboard.online")} value={now ? number(now.online) : "–"} hint={t("dashboard.onlineHint")} lead />
              <Tile name={t("dashboard.rooms")} value={now ? number(now.rooms) : "–"} />
              <Tile name={t("dashboard.messages")} value={now ? number(now.messages) : "–"} hint={t("dashboard.messagesHint")} />
              <Tile
                name={t("dashboard.players")}
                value={totals.data ? number(totals.data.players) : "–"}
                hint={totals.data && t("dashboard.playersHint", { count: totals.data.new_players })}
              />
            </dl>

            <div className="mt-5 grid gap-5 xl:grid-cols-2">
              {charts.map((c) => (
                <section key={c.title} className="rounded-lg border border-line bg-panel p-5">
                  <div className="mb-4 flex flex-wrap items-start justify-between gap-x-6 gap-y-2">
                    <div>
                      <h2 className="font-semibold">{c.title}</h2>
                      <p className="text-sm text-soft">{c.hint}</p>
                    </div>
                    <ul className="flex gap-5 text-sm">
                      {now && c.series.map((s) => (
                        <li key={s.name}>
                          <span className="flex items-center gap-1.5 text-soft">
                            {c.series.length > 1 && <span className="h-0.5 w-3 rounded" style={{ background: s.color }} />}
                            {s.name}
                          </span>
                          <strong className="text-lg font-semibold tabular-nums">{c.format(s.value(now))}</strong>
                        </li>
                      ))}
                    </ul>
                  </div>
                  {!now ? (
                    <p className="grid h-42 place-items-center text-soft">{t("dashboard.waiting")}</p>
                  ) : tables ? (
                    <LiveTable samples={samples} series={c.series} format={c.format} />
                  ) : (
                    <LiveChart label={c.title} samples={samples} series={c.series} max={c.max} format={c.format} />
                  )}
                </section>
              ))}
            </div>

            <div className="mt-5 grid items-start gap-5 xl:grid-cols-2">
              <section className="rounded-lg border border-line bg-panel p-5">
                <h2 className="font-semibold">{t("dashboard.storage")}</h2>
                <dl className="mt-3 divide-y divide-line">
                  <Row name={t("dashboard.disk")} value={t("dashboard.diskValue", { used: bytes(machine.disk_used), total: bytes(machine.disk_total) })}>
                    <Meter share={full} />
                  </Row>
                  <Row
                    name={t("dashboard.database")}
                    value={totals.data ? bytes(totals.data.database_bytes) : "–"}
                    hint={database.ok ? t("dashboard.databaseHint", { ms: number(database.ms, 1) }) : t("dashboard.dbDown")}
                  />
                  <Row name={t("dashboard.cache")} value={cache.ok ? t("dashboard.databaseHint", { ms: number(cache.ms, 1) }) : t("dashboard.cacheDown")} />
                  <Row name={t("dashboard.objects")} value={totals.data ? number(totals.data.objects) : "–"} />
                  <Row name={t("dashboard.active")} value={totals.data ? number(totals.data.active_players) : "–"} />
                  <Row
                    name={t("dashboard.congestion")}
                    value={machine.congestion_control.toUpperCase() || "–"}
                    hint={machine.congestion_control === "bbr" ? t("dashboard.congestionBbr") : undefined}
                  />
                  <Row name={t("dashboard.version")} value={me.version} />
                </dl>
              </section>
              {!me.node && <section className="rounded-lg border border-line bg-panel p-5">
                <h2 className="font-semibold">{t("dashboard.byProject")}</h2>
                {projects.data?.length === 0 ? (
                  <p className="mt-3 text-soft">
                    {t("dashboard.none")}. <Link to="/projects" className="text-accent underline">{t("dashboard.create")}</Link>
                  </p>
                ) : (
                  <table className="mt-3 w-full text-left">
                    <thead className="border-b border-line text-sm text-soft">
                      <tr>
                        <th className="py-2 font-medium">{t("dashboard.name")}</th>
                        <th className="py-2 pl-4 text-right font-medium">{t("dashboard.total")}</th>
                        <th className="py-2 pl-4 text-right font-medium">{t("dashboard.online")}</th>
                        <th className="py-2 pl-4 text-right font-medium">{t("project.rooms")}</th>
                      </tr>
                    </thead>
                    <tbody className="divide-y divide-line">
                      {projects.data
                        ?.toSorted((a, b) => (online.data?.[b.id]?.players ?? 0) - (online.data?.[a.id]?.players ?? 0))
                        .slice(0, 8)
                        .map((p) => (
                          <tr key={p.id} className="tabular-nums">
                            <td className="max-w-0 w-full py-2">
                              <Link to={`/projects/${p.id}/rooms`} className="flex items-center gap-3 font-medium hover:text-accent">
                                <ProjectImage project={p} className="size-8 shrink-0 rounded text-sm" />
                                <span className="truncate">{p.name}</span>
                              </Link>
                            </td>
                            <td className="py-2 pl-4 text-right">{number(p.player_count)}</td>
                            <td className="py-2 pl-4 text-right">{number(online.data?.[p.id]?.players ?? 0)}</td>
                            <td className="py-2 pl-4 text-right">{number(online.data?.[p.id]?.rooms ?? 0)}</td>
                          </tr>
                        ))}
                    </tbody>
                  </table>
                )}
              </section>}
            </div>
          </>
        );
      }}
    </Loadable>
  );
}

function Tile({ name, value, hint, lead }: { name: string; value: string; hint?: string; lead?: boolean }) {
  return (
    <div className="bg-panel p-4 sm:p-5">
      <dt className="text-soft">{name}</dt>
      <dd>
        <span className={`block leading-tight font-semibold tracking-tight ${lead ? "text-5xl text-accent" : "text-3xl"}`}>{value}</span>
        {hint && <span className="mt-1 block text-sm text-soft">{hint}</span>}
      </dd>
    </div>
  );
}

function Row({ name, value, hint, children }: { name: string; value: string; hint?: string; children?: ReactNode }) {
  return (
    <div className="py-2.5">
      <div className="flex flex-wrap items-baseline justify-between gap-x-4">
        <dt className="text-soft">{name}</dt>
        <dd className="text-right font-medium tabular-nums">
          {value}
          {hint && <span className="font-normal text-soft"> · {hint}</span>}
        </dd>
      </div>
      {children}
    </div>
  );
}

export function Meter({ share }: { share: number }) {
  const high = share > 0.9;
  return (
    <span aria-hidden className={`mt-2 block h-2 overflow-hidden rounded-full ${high ? "bg-rust-wash" : "bg-accent-wash"}`}>
      <span className={`block h-full rounded-full ${high ? "bg-rust" : "bg-accent"}`} style={{ width: `${Math.min(share, 1) * 100}%` }} />
    </span>
  );
}
