import { useQuery, useQueryClient } from "@tanstack/react-query";
import { useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { type LogEntry, type ScriptVersion, call } from "../api";
import { bytes, errorText, when } from "../i18n";
import { Button, Card, CopyBox, Dialog, Form, Loadable, useToast } from "../ui";

export function Scripts({ project }: { project: string }) {
  const { t } = useTranslation();
  const client = useQueryClient();
  const toast = useToast();
  const file = useRef<HTMLInputElement>(null);
  const [busy, setBusy] = useState(false);
  /** `null` asks to turn the script off. */
  const [choice, setChoice] = useState<number | null>();
  const path = `/projects/${project}/scripts`;
  const query = useQuery({
    queryKey: ["scripts", project],
    queryFn: () => call<{ versions: ScriptVersion[] }>("GET", path),
    // Deploys usually come from the terminal.
    refetchInterval: 5000,
  });
  const reload = () =>
    Promise.all([["scripts", project], ["audit"]].map((queryKey) => client.invalidateQueries({ queryKey })));

  async function upload(f: File) {
    setBusy(true);
    try {
      const v = await call<ScriptVersion>("POST", `${path}?note=${encodeURIComponent(f.name.slice(0, 200))}`, f);
      await reload();
      toast(t("scripts.uploaded", { version: v.version }));
    } catch (e) {
      toast(errorText(e));
    } finally {
      setBusy(false);
    }
  }
  const uploadButton = (
    <>
      <Button disabled={busy} onClick={() => file.current?.click()}>{t("scripts.upload")}</Button>
      <input
        ref={file}
        type="file"
        hidden
        accept=".wasm,application/wasm"
        onChange={(e) => {
          const f = e.target.files?.[0];
          e.target.value = "";
          if (f) void upload(f);
        }}
      />
    </>
  );
  const cell = "px-4 py-2.5";
  return (
    <>
      <Loadable query={query}>
        {({ versions }) => {
          const active = versions.find((v) => v.active);
          if (!versions.length) {
            const steps: [string, string][] = [
              [t("scripts.step1"), "cargo install --git https://github.com/GameMasterx95/RustMesh rustmesh-cli\nrustup target add wasm32-wasip2"],
              [t("scripts.step2"), "rmesh new my-script\ncd my-script"],
              [t("scripts.step3"), "rmesh deploy"],
            ];
            return (
              <div className="max-w-3xl">
                <Card title={t("scripts.empty")} lead={t("scripts.emptyLead")}>
                  <ol className="grid gap-5">
                    {steps.map(([title, command], i) => (
                      <li key={title}>
                        <h3 className="mb-2 font-medium">{i + 1}. {title}</h3>
                        <CopyBox multiline value={command} />
                      </li>
                    ))}
                  </ol>
                  <div className="mt-5">{uploadButton}</div>
                </Card>
              </div>
            );
          }
          const offers: [string, string[]][] = active
            ? [
                [t("scripts.functions"), active.manifest.functions],
                [t("scripts.hooks"), active.manifest.hooks],
                [
                  t("scripts.rooms"),
                  active.manifest.rooms.map(
                    (r) => `${r.kind} · ${r.tick_rate ? t("scripts.ticks", { count: r.tick_rate }) : t("scripts.noTicks")}`,
                  ),
                ],
              ]
            : [];
          return (
            <div className="grid gap-5">
              <section className="rounded-lg border border-line bg-panel p-5 sm:p-6">
                <div className="flex flex-wrap items-start justify-between gap-4">
                  <div>
                    <h2 className="text-lg font-semibold">
                      {active ? t("scripts.running", { version: active.version }) : t("scripts.off")}
                    </h2>
                    <p className="text-soft">{t(active ? "scripts.lead" : "scripts.offLead")}</p>
                  </div>
                  <div className="flex gap-2">
                    {uploadButton}
                    {active && <Button tone="quiet" onClick={() => setChoice(null)}>{t("scripts.turnOff")}</Button>}
                  </div>
                </div>
                {active && (
                  <dl className="mt-5 grid gap-5 sm:grid-cols-3">
                    {offers.map(([name, list]) => (
                      <div key={name}>
                        <dt className="text-sm text-soft">{name}</dt>
                        {list.length ? (
                          list.map((x) => <dd key={x} className="font-mono text-[13px] leading-6 break-all">{x}</dd>)
                        ) : (
                          <dd className="text-soft">{t("scripts.nothing")}</dd>
                        )}
                      </div>
                    ))}
                  </dl>
                )}
              </section>
              <Log project={project} />
              <section>
                <h2 className="mb-3 text-lg font-semibold">{t("scripts.versions")}</h2>
                <div className="overflow-x-auto rounded-lg border border-line bg-panel">
                  <table className="w-full min-w-[44rem] text-left">
                    <thead className="border-b border-line text-sm text-soft">
                      <tr>
                        <th className={cell}>{t("scripts.version")}</th>
                        <th className={cell}>{t("scripts.note")}</th>
                        <th className={cell}>{t("scripts.date")}</th>
                        <th className={cell}>{t("scripts.by")}</th>
                        <th className={cell}>{t("scripts.size")}</th>
                        <th />
                      </tr>
                    </thead>
                    <tbody className="divide-y divide-line">
                      {versions.map((v) => (
                        <tr key={v.version}>
                          <td className={`${cell} font-medium tabular-nums`}>{v.version}</td>
                          <td className={`${cell} max-w-64 truncate`} title={v.note ?? undefined}>{v.note ?? <span className="text-soft">–</span>}</td>
                          <td className={`${cell} text-sm whitespace-nowrap tabular-nums text-soft`}>{when(v.created_at)}</td>
                          <td className={`${cell} text-sm text-soft`}>{v.created_by}</td>
                          <td className={`${cell} text-sm whitespace-nowrap tabular-nums text-soft`}>{bytes(v.bytes)}</td>
                          <td className="px-4 py-1.5 text-right whitespace-nowrap">
                            {v.active ? (
                              <span className="rounded bg-accent-wash px-2 py-0.5 text-sm text-accent">{t("scripts.inUse")}</span>
                            ) : (
                              <Button tone="quiet" className="min-h-8 px-2.5 text-sm" onClick={() => setChoice(v.version)}>{t("scripts.use")}</Button>
                            )}
                          </td>
                        </tr>
                      ))}
                    </tbody>
                  </table>
                </div>
              </section>
            </div>
          );
        }}
      </Loadable>
      {choice !== undefined && (
        <Dialog
          title={choice === null ? t("scripts.offTitle") : t("scripts.useTitle", { version: choice })}
          lead={t(choice === null ? "scripts.offLead" : "scripts.useLead")}
          onClose={() => setChoice(undefined)}
        >
          <Form
            submit={t(choice === null ? "scripts.turnOff" : "scripts.use")}
            tone={choice === null ? "danger" : "main"}
            onCancel={() => setChoice(undefined)}
            onSubmit={async () => {
              await call("PUT", path, { version: choice });
              setChoice(undefined);
              await reload();
              toast(t("scripts.changed"));
            }}
          />
        </Dialog>
      )}
    </>
  );
}

const KEEP = 1000;

function Log({ project }: { project: string }) {
  const { t, i18n } = useTranslation();
  const [problems, setProblems] = useState(false);
  const [entries, setEntries] = useState<LogEntry[]>([]);
  const box = useRef<HTMLDivElement>(null);
  /** Follows new lines unless the reader scrolled up. */
  const follow = useRef(true);
  const last = useRef(0);
  useQuery({
    queryKey: ["script-log", project],
    refetchInterval: 1000,
    staleTime: 0,
    gcTime: 0,
    queryFn: async () => {
      const { entries: more } = await call<{ entries: LogEntry[] }>("GET", `/projects/${project}/scripts/logs?after=${last.current}`);
      if (more.length) {
        // Numbers that go back mean that the server restarted.
        const fresh = more[0]!.seq <= last.current;
        last.current = more.at(-1)!.seq;
        setEntries((old) => [...(fresh ? [] : old), ...more].slice(-KEEP));
      }
      return last.current;
    },
  });
  useEffect(() => {
    if (follow.current && box.current) box.current.scrollTop = box.current.scrollHeight;
  }, [entries, problems]);

  const time = new Intl.DateTimeFormat(i18n.language, { timeStyle: "medium" });
  const shown = problems ? entries.filter((e) => e.level === "warn" || e.level === "error") : entries;
  return (
    <section>
      <div className="mb-3 flex flex-wrap items-end justify-between gap-3">
        <div>
          <h2 className="text-lg font-semibold">{t("scripts.log")}</h2>
          <p className="text-sm text-soft">{t("scripts.logLead")}</p>
        </div>
        <label className="flex min-h-10 items-center gap-2">
          <input type="checkbox" checked={problems} onChange={(e) => setProblems(e.target.checked)} className="size-4 accent-(--accent)" />
          {t("scripts.errorsOnly")}
        </label>
      </div>
      <div
        ref={box}
        tabIndex={0}
        role="log"
        aria-label={t("scripts.log")}
        onScroll={(e) => {
          const el = e.currentTarget;
          follow.current = el.scrollHeight - el.scrollTop - el.clientHeight < 40;
        }}
        className="h-80 overflow-auto rounded-lg border border-line bg-panel p-4 font-mono text-[13px] leading-6"
      >
        {!shown.length && <p className="font-sans text-soft">{t("scripts.logEmpty")}</p>}
        {shown.map((e) => (
          <p key={e.seq} className="break-words whitespace-pre-wrap">
            <span className="text-soft">{time.format(new Date(e.at))}</span>{" "}
            <span className={e.level === "error" || e.level === "warn" ? "font-semibold text-rust" : "text-accent"}>{e.level}</span>{" "}
            <span className="text-soft">{e.source}</span> {e.message}
          </p>
        ))}
      </div>
    </section>
  );
}
