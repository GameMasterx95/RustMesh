import { useQuery, useQueryClient } from "@tanstack/react-query";
import { type ReactNode, useState } from "react";
import { useTranslation } from "react-i18next";
import { type ClusterMain, type ClusterNode, type ClusterServer, call } from "../api";
import { bytes, errorText, number } from "../i18n";
import { Button, Card, CopyBox, Dialog, Field, Form, Loadable, Notice, PageHead, inputClass, useToast } from "../ui";
import { Meter } from "./dashboard";

export function ClusterPage() {
  const { t } = useTranslation();
  const query = useQuery({
    queryKey: ["cluster"],
    queryFn: () => call<ClusterMain | ClusterNode>("GET", "/cluster"),
    refetchInterval: 2000,
  });
  return <Loadable query={query}>{(c) => (c.role === "node" ? <Node node={c} /> : <Main cluster={c} title={t("cluster.title")} />)}</Loadable>;
}

function useDone() {
  const client = useQueryClient();
  const toast = useToast();
  return async (message: string) => {
    await Promise.all([["cluster"], ["audit"]].map((queryKey) => client.invalidateQueries({ queryKey })));
    toast(message);
  };
}

const tag = "rounded border border-line px-2 py-0.5 text-sm text-soft";

function Machine({
  name,
  region,
  tags,
  figures,
  players,
  capacity,
  children,
}: {
  name: string;
  region: string;
  tags: ReactNode;
  figures: [string, string][];
  players: number;
  capacity: number;
  children: ReactNode;
}) {
  const { t } = useTranslation();
  return (
    <li className="flex flex-col rounded-lg border border-line bg-panel p-5">
      <div className="flex items-start justify-between gap-3">
        <div className="min-w-0">
          <h2 className="truncate text-lg font-semibold">{name}</h2>
          <p className="min-h-5 text-sm text-soft">{region}</p>
        </div>
        <div className="flex flex-wrap justify-end gap-1.5">{tags}</div>
      </div>
      <p className="mt-3 flex items-baseline justify-between">
        <span className="text-soft">{t("cluster.players")}</span>
        <span className="font-semibold tabular-nums">
          {number(players)}<span className="font-normal text-soft"> / {number(capacity)}</span>
        </span>
      </p>
      <Meter share={players / capacity} />
      <dl className="mt-3 grid grid-cols-2 gap-x-6 text-sm">
        {figures.map(([label, value]) => (
          <div key={label} className="flex justify-between border-t border-line py-1.5">
            <dt className="text-soft">{label}</dt>
            <dd className="tabular-nums">{value}</dd>
          </div>
        ))}
      </dl>
      <div className="mt-auto flex flex-wrap gap-2 pt-4">{children}</div>
    </li>
  );
}

function Main({ cluster, title }: { cluster: ClusterMain; title: string }) {
  const { t } = useTranslation();
  const done = useDone();
  const [adding, setAdding] = useState(false);
  const [editing, setEditing] = useState<ClusterServer>();
  const [removing, setRemoving] = useState<ClusterServer>();
  const [own, setOwn] = useState(false);
  const [key, setKey] = useState(false);
  const { settings, servers } = cluster;
  const add = <Button tone="main" onClick={() => setAdding(true)}>{t("cluster.add")}</Button>;
  if (cluster.replaced) {
    return (
      <div className="max-w-3xl">
        <PageHead title={title} />
        <div className="grid gap-5">
          <Notice>⚠ {t("cluster.replaced")}</Notice>
          <Card title={t("cluster.ownKey")}><CopyBox value={cluster.key} /></Card>
        </div>
      </div>
    );
  }
  return (
    <>
      <PageHead title={title} lead={t("cluster.lead")}>{add}</PageHead>
      {!cluster.serving && <div className="mb-5"><Notice>⚠ {t("cluster.notServing")}</Notice></div>}
      <ul className="grid gap-4 md:grid-cols-2 xl:grid-cols-3">
        <Machine
          name={settings.name}
          region={settings.region}
          tags={
            <>
              <span className="rounded bg-accent-wash px-2 py-0.5 text-sm text-accent">{t("cluster.main")}</span>
              {!settings.hosts && <span className={tag}>{t("cluster.noHost")}</span>}
            </>
          }
          players={cluster.players}
          capacity={settings.capacity}
          figures={[[t("cluster.rooms"), number(cluster.rooms)]]}
        >
          <Button className="min-h-8 px-3 text-sm" onClick={() => setOwn(true)}>{t("cluster.edit")}</Button>
        </Machine>
        {servers.map((s) => (
          <Machine
            key={s.id}
            name={s.name}
            region={s.region}
            tags={
              <>
                {!s.up && <span className="rounded bg-rust-wash px-2 py-0.5 text-sm text-rust">{t("cluster.off")}</span>}
                {s.draining && <span className={tag}>{t("cluster.draining")}</span>}
                {settings.standby === s.id && <span className="rounded bg-accent-wash px-2 py-0.5 text-sm text-accent">{t("cluster.standbyTag")}</span>}
              </>
            }
            players={s.players}
            capacity={s.capacity}
            figures={[
              [t("cluster.rooms"), number(s.rooms)],
              [t("cluster.cpu"), s.up && s.cpu !== undefined ? `${number(s.cpu)}%` : "–"],
              [t("cluster.memory"), s.up && s.memory_total ? `${number((s.memory! / s.memory_total) * 100)}%` : "–"],
              [t("cluster.ping"), s.up && s.ping_ms !== null ? t("cluster.ms", { ms: number(s.ping_ms, s.ping_ms < 10 ? 1 : 0) }) : "–"],
              [t("cluster.version"), s.version ?? "–"],
            ]}
          >
            {!s.up && s.problem && <p className="w-full text-sm text-rust">{t("errors.server_unavailable")}</p>}
            <Button className="min-h-8 px-3 text-sm" onClick={() => setEditing(s)}>{t("cluster.edit")}</Button>
            <Button tone="quiet" className="min-h-8 px-3 text-sm" onClick={() => setRemoving(s)}>{t("cluster.remove")}</Button>
          </Machine>
        ))}
        {!servers.length && (
          <li className="grid place-content-center rounded-lg border border-dashed border-line p-6 text-center">
            <p className="font-semibold">{t("cluster.alone")}</p>
            <p className="mt-1 text-soft">{t("cluster.aloneLead")}</p>
          </li>
        )}
      </ul>

      <div className="mt-5 grid items-start gap-5 xl:grid-cols-2">
        {!!servers.length && <Standby cluster={cluster} />}
        {!servers.length && (
          <Card title={t("cluster.ownKey")} lead={t("cluster.ownKeyLead")}>
            {key ? <CopyBox value={cluster.key} /> : <Button onClick={() => setKey(true)}>{t("cluster.show")}</Button>}
          </Card>
        )}
      </div>

      {adding && (
        <ServerDialog
          title={t("cluster.add")}
          onClose={() => setAdding(false)}
          onSave={async (body) => {
            await call("POST", "/cluster/servers", body);
            setAdding(false);
            await done(t("cluster.added"));
          }}
        />
      )}
      {editing && (
        <ServerDialog
          title={editing.name}
          server={editing}
          onClose={() => setEditing(undefined)}
          onSave={async (body) => {
            await call("PATCH", `/cluster/servers/${editing.id}`, body);
            setEditing(undefined);
            await done(t("common.saved"));
          }}
        />
      )}
      {removing && (
        <Dialog title={t("cluster.removeTitle", { name: removing.name })} lead={t("cluster.removeLead")} onClose={() => setRemoving(undefined)}>
          <Form
            submit={t("cluster.remove")}
            tone="danger"
            onCancel={() => setRemoving(undefined)}
            onSubmit={async () => {
              await call("DELETE", `/cluster/servers/${removing.id}`);
              setRemoving(undefined);
              await done(t("cluster.removed"));
            }}
          />
        </Dialog>
      )}
      {own && (
        <Dialog title={t("cluster.this")} onClose={() => setOwn(false)}>
          <Form
            submit={t("common.save")}
            onCancel={() => setOwn(false)}
            onSubmit={async (d) => {
              await call("PUT", "/cluster/settings", {
                name: d.name,
                region: d.region,
                hosts: d.hosts === "on",
                capacity: Number(d.capacity),
                ping_weight: Number(d.ping_weight) / 100,
              });
              setOwn(false);
              await done(t("common.saved"));
            }}
          >
            <Field label={t("cluster.name")} name="name" defaultValue={settings.name} maxLength={40} required />
            <Field label={t("cluster.region")} hint={t("cluster.regionHint")} name="region" defaultValue={settings.region} maxLength={40} optional />
            <Field label={t("cluster.capacity")} hint={t("cluster.capacityHint")} name="capacity" type="number" min={1} max={1_000_000} defaultValue={settings.capacity} required />
            <Check name="hosts" on={settings.hosts} label={t("cluster.hosts")} hint={t("cluster.hostsHint")} />
            <label className="block">
              <span className="mb-1.5 block font-medium">{t("cluster.weight")}</span>
              <input type="range" name="ping_weight" min={0} max={100} step={5} defaultValue={settings.ping_weight * 100} className="w-full accent-(--accent)" />
              <span className="flex justify-between text-sm text-soft"><span>{t("cluster.free")}</span><span>{t("cluster.near")}</span></span>
            </label>
          </Form>
        </Dialog>
      )}
    </>
  );
}

function Check({ name, on, label, hint }: { name: string; on: boolean; label: string; hint: string }) {
  return (
    <label className="flex gap-3">
      <input type="checkbox" name={name} defaultChecked={on} className="mt-1 size-4 shrink-0 accent-(--accent)" />
      <span>
        <span className="font-medium">{label}</span>
        <span className="block text-sm text-soft">{hint}</span>
      </span>
    </label>
  );
}

function ServerDialog({
  title,
  server,
  onClose,
  onSave,
}: {
  title: string;
  server?: ClusterServer;
  onClose: () => void;
  onSave: (body: object) => Promise<void>;
}) {
  const { t } = useTranslation();
  return (
    <Dialog title={title} onClose={onClose}>
      <Form
        submit={server ? t("common.save") : t("cluster.add")}
        onCancel={onClose}
        onSubmit={(d) => onSave({ ...d, capacity: Number(d.capacity), draining: d.draining === "on" })}
      >
        <Field label={t("cluster.name")} name="name" defaultValue={server?.name} maxLength={40} autoFocus required />
        <Field label={t("cluster.region")} hint={t("cluster.regionHint")} name="region" defaultValue={server?.region} maxLength={40} optional />
        <Field label={t("cluster.address")} hint={t("cluster.addressHint")} name="address" defaultValue={server?.address} spellCheck={false} required />
        <Field label={t("cluster.url")} hint={t("cluster.urlHint")} name="public_url" defaultValue={server?.public_url} spellCheck={false} required />
        <Field label={t("cluster.capacity")} hint={t("cluster.capacityHint")} name="capacity" type="number" min={1} max={1_000_000} defaultValue={server?.capacity ?? 1000} required />
        {server ? (
          <Check name="draining" on={server.draining} label={t("cluster.drain")} hint={t("cluster.drainHint")} />
        ) : (
          <Field label={t("cluster.key")} hint={t("cluster.keyHint")} name="key" autoComplete="off" spellCheck={false} required />
        )}
      </Form>
    </Dialog>
  );
}

function Standby({ cluster }: { cluster: ClusterMain }) {
  const { t } = useTranslation();
  const done = useDone();
  const toast = useToast();
  const [busy, setBusy] = useState(false);
  const { settings, servers, behind_bytes } = cluster;
  const [choice, setChoice] = useState(settings.standby ?? "");
  const standby = servers.find((s) => s.id === settings.standby);
  async function run(work: () => Promise<unknown>) {
    setBusy(true);
    try {
      await work();
      await done(t("cluster.standbyChanged"));
    } catch (e) {
      toast(errorText(e));
    } finally {
      setBusy(false);
    }
  }
  const choose = (server: string) => run(() => call("PUT", "/cluster/standby", { server: server || null }));
  const state = !standby
    ? undefined
    : behind_bytes === null
      ? t("cluster.lost")
      : !standby.up
        ? t("cluster.copyOff")
        : standby.copy?.ready
          ? t("cluster.ready", { behind: bytes(behind_bytes) })
          : t("cluster.copying");
  return (
    <Card title={t("cluster.standby")} lead={t("cluster.standbyLead")}>
      <div className="flex flex-wrap gap-2">
        <select value={choice} onChange={(e) => setChoice(e.target.value)} aria-label={t("cluster.standby")} className={`${inputClass} flex-1 basis-40`}>
          <option value="">{t("cluster.standbyNone")}</option>
          {servers.map((s) => <option key={s.id} value={s.id}>{s.name}</option>)}
        </select>
        <Button disabled={busy || choice === (settings.standby ?? "")} onClick={() => choose(choice)}>{t("cluster.choose")}</Button>
      </div>
      {standby && (
        <>
          <p aria-live="polite" className="mt-3">
            <span aria-hidden className={`mr-2 inline-block size-2 rounded-full ${standby.up && standby.copy?.ready && behind_bytes !== null ? "bg-accent" : "bg-rust"}`} />
            {state}
          </p>
          {behind_bytes === null && <Button className="mt-3" disabled={busy} onClick={() => choose(standby.id)}>{t("cluster.again")}</Button>}
          <label className="mt-5 flex gap-3 border-t border-line pt-5">
            <input
              type="checkbox"
              checked={settings.automatic}
              disabled={busy}
              onChange={(e) => run(() => call("PUT", "/cluster/automatic", { on: e.target.checked }))}
              className="mt-1 size-4 shrink-0 accent-(--accent)"
            />
            <span>
              <span className="font-medium">{t("cluster.auto")}</span>
              <span className="block text-sm text-soft">{t("cluster.autoHint")}</span>
              {!settings.automatic && <span className="mt-1 block text-sm text-soft">{t("cluster.manualHint")}</span>}
            </span>
          </label>
        </>
      )}
    </Card>
  );
}

function Node({ node }: { node: ClusterNode }) {
  const { t } = useTranslation();
  const [action, setAction] = useState<"leave" | "promote">();
  const [restarting, setRestarting] = useState(false);
  if (restarting) return <p role="status" className="py-14 text-center text-lg">{t("cluster.restarting")}</p>;
  return (
    <div className="max-w-3xl">
      <PageHead title={t("cluster.node", { main: node.main })} lead={t("cluster.nodeLead")} />
      <div className="grid gap-5">
        {node.silent_seconds > 5 && <Notice>⚠ {t("cluster.silent", { seconds: number(node.silent_seconds) })}</Notice>}
        {node.standby && (
          <Card title={t("cluster.promote")} lead={`${t("cluster.isStandby")} ${t("cluster.promoteLead")}`}>
            <Button tone="danger" disabled={!node.standby.ready} onClick={() => setAction("promote")}>{t("cluster.promote")}</Button>
          </Card>
        )}
        <Card title={t("cluster.leave")} lead={t("cluster.leaveLead")}>
          <Button tone="danger" onClick={() => setAction("leave")}>{t("cluster.leave")}</Button>
        </Card>
      </div>
      {action && (
        <Dialog title={t(`cluster.${action}`)} lead={t(`cluster.${action}Lead`)} onClose={() => setAction(undefined)}>
          <Form
            submit={t(`cluster.${action}`)}
            tone="danger"
            onCancel={() => setAction(undefined)}
            onSubmit={async (d) => {
              await call("POST", `/cluster/${action}`, d);
              setRestarting(true);
              // The session belongs to the old role, so the page starts from the beginning.
              for (let i = 0; i < 40; i++) {
                await new Promise((r) => setTimeout(r, 1000));
                if (await fetch("/api/me").then((r) => r.status < 500, () => false)) break;
              }
              location.reload();
            }}
          >
            <Field label={t("cluster.password")} name="password" type="password" autoComplete="current-password" autoFocus required />
          </Form>
        </Dialog>
      )}
    </div>
  );
}
