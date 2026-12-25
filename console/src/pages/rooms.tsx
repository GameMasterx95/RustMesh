import { useQuery, useQueryClient } from "@tanstack/react-query";
import { useState } from "react";
import { useTranslation } from "react-i18next";
import { type Room, call } from "../api";
import { when } from "../i18n";
import { Button, Dialog, Empty, Form, Loadable, useToast } from "../ui";

export function Rooms({ project }: { project: string }) {
  const { t } = useTranslation();
  const client = useQueryClient();
  const toast = useToast();
  const [closing, setClosing] = useState<Room>();
  const [kicking, setKicking] = useState<{ room: Room; id: string; name: string }>();
  const path = `/projects/${project}/rooms`;
  const query = useQuery({
    queryKey: ["rooms", project],
    queryFn: () => call<{ online: number; rooms: Room[] }>("GET", path),
    refetchInterval: 2000,
  });
  const title = (r: Room) => r.name ?? t("rooms.unnamed", { code: r.code });
  async function done(message: string) {
    await Promise.all([["rooms", project], ["audit"]].map((queryKey) => client.invalidateQueries({ queryKey })));
    toast(t(message));
  }
  const tag = "rounded border border-line px-2 py-0.5 text-sm text-soft";
  return (
    <>
      <Loadable query={query}>
        {({ online, rooms }) =>
          !rooms.length ? (
            <Empty title={t("rooms.empty")} lead={t("rooms.emptyLead")} />
          ) : (
            <>
              <p aria-live="polite" className="mb-4 text-lg font-semibold">
                {t("rooms.summaryText", { players: online, rooms: t("rooms.rooms", { count: rooms.length }) })}
              </p>
              <ul className="grid gap-4 lg:grid-cols-2">
                {rooms.map((r) => (
                  <li key={r.id} className="flex flex-col rounded-lg border border-line bg-panel p-5">
                    <div className="flex items-start justify-between gap-4">
                      <div className="min-w-0">
                        <h2 className="truncate text-lg font-semibold">{title(r)}</h2>
                        <p className="text-sm text-soft">
                          {t("rooms.code")} <code className="font-mono text-ink">{r.code}</code>
                        </p>
                      </div>
                      <p className="shrink-0 text-2xl font-semibold tabular-nums">
                        {r.players}<span className="text-soft">/{r.max_players}</span>
                      </p>
                    </div>
                    <span aria-hidden className="mt-3 block h-2 overflow-hidden rounded-full bg-accent-wash">
                      <span className="block h-full rounded-full bg-accent transition-[width]" style={{ width: `${(r.players / r.max_players) * 100}%` }} />
                    </span>
                    <ul className="mt-3 divide-y divide-line">
                      {r.members.map((m) => {
                        const name = m.name ?? `${t("rooms.guest")} ${m.id.slice(-6)}`;
                        return (
                          <li key={m.id} className="flex min-h-10 items-center gap-2.5">
                            <span aria-hidden className={`size-2 shrink-0 rounded-full ${m.connected ? "bg-accent" : "border border-soft"}`} />
                            <span className="min-w-0 truncate">{name}</span>
                            {m.host && <span className={tag}>{t("rooms.host")}</span>}
                            {!m.connected && <span className="text-sm text-soft">{t("rooms.away")}</span>}
                            <Button tone="quiet" className="ml-auto min-h-8 px-2.5 text-sm" onClick={() => setKicking({ room: r, id: m.id, name })}>
                              {t("rooms.kick")}
                            </Button>
                          </li>
                        );
                      })}
                    </ul>
                    {Object.keys(r.metadata).length > 0 && (
                      <p className="mt-2 text-sm text-soft">
                        {t("rooms.metadata")}{" "}
                        <code className="font-mono text-[13px] break-all">{JSON.stringify(r.metadata).slice(0, 200)}</code>
                      </p>
                    )}
                    <div className="mt-auto flex flex-wrap items-center gap-2 pt-4">
                      <span className={tag}>{r.server}</span>
                      {r.kind && <span className="rounded bg-accent-wash px-2 py-0.5 text-sm text-accent">{r.kind}</span>}
                      {r.private && <span className={tag}>{t("rooms.private")}</span>}
                      {r.has_password && <span className={tag}>{t("rooms.password")}</span>}
                      {!r.open && <span className={tag}>{t("rooms.closed")}</span>}
                      <span className="text-sm text-soft">{t("rooms.created", { date: when(r.created_at) })}</span>
                      <Button className="ml-auto min-h-8 px-3 text-sm" onClick={() => setClosing(r)}>{t("rooms.close")}</Button>
                    </div>
                  </li>
                ))}
              </ul>
            </>
          )
        }
      </Loadable>
      {closing && (
        <Dialog title={t("rooms.closeTitle", { name: title(closing) })} lead={t("rooms.closeLead")} onClose={() => setClosing(undefined)}>
          <Form
            submit={t("rooms.close")}
            tone="danger"
            onCancel={() => setClosing(undefined)}
            onSubmit={async () => {
              await call("DELETE", `${path}/${closing.id}`);
              setClosing(undefined);
              await done("rooms.closed_toast");
            }}
          />
        </Dialog>
      )}
      {kicking && (
        <Dialog title={t("rooms.kickTitle", { name: kicking.name })} lead={t("rooms.kickLead")} onClose={() => setKicking(undefined)}>
          <Form
            submit={t("rooms.kick")}
            tone="danger"
            onCancel={() => setKicking(undefined)}
            onSubmit={async () => {
              await call("DELETE", `${path}/${kicking.room.id}/players/${kicking.id}`);
              setKicking(undefined);
              await done("rooms.kicked_toast");
            }}
          />
        </Dialog>
      )}
    </>
  );
}
