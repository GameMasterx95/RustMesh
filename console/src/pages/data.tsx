import { keepPreviousData, useInfiniteQuery, useQuery, useQueryClient } from "@tanstack/react-query";
import { useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { useSearchParams } from "react-router";
import { type Access, type ObjectPage, type Player, type PlayerPage, type StoredObject, call } from "../api";
import { errorText, when } from "../i18n";
import { Button, Dialog, Empty, Field, Form, Loadable, Notice, inputClass, useToast } from "../ui";
import { playerName } from "./players";

type Portable = Pick<StoredObject, "collection" | "key" | "value" | "read" | "write">;

function parse(text: string): { value?: unknown; bad?: boolean } {
  try {
    return { value: JSON.parse(text) };
  } catch {
    return { bad: true };
  }
}

function readExport(text: string): Portable[] | undefined {
  const objects = (parse(text).value as { objects?: unknown } | null | undefined)?.objects;
  const ok =
    Array.isArray(objects) &&
    objects.length > 0 &&
    objects.every((o) => o && typeof o.collection === "string" && typeof o.key === "string" && "value" in o);
  return ok ? (objects as Portable[]) : undefined;
}

export function Data({ project }: { project: string }) {
  const { t } = useTranslation();
  const client = useQueryClient();
  const toast = useToast();
  const [params, setParams] = useSearchParams();
  const player = params.get("player");
  const file = useRef<HTMLInputElement>(null);
  const [collection, setCollection] = useState("");
  const [typed, setTyped] = useState("");
  const [where, setWhere] = useState("");
  const [editing, setEditing] = useState<StoredObject | "new">();
  const [deleting, setDeleting] = useState<StoredObject>();
  const [importing, setImporting] = useState<{ name: string; objects: Portable[] }>();
  const badWhere = typed.trim() !== "" && !!parse(typed).bad;
  useEffect(() => {
    if (badWhere) return;
    const timer = setTimeout(() => setWhere(typed.trim()), 300);
    return () => clearTimeout(timer);
  }, [typed, badWhere]);
  useEffect(() => setCollection(""), [player]);

  const base = `/projects/${project}`;
  function page(before: number, limit: number) {
    const q = new URLSearchParams({ limit: String(limit) });
    if (player) q.set("owner", player);
    if (collection) q.set("collection", collection);
    if (where) q.set("where", where);
    if (before) q.set("before", String(before));
    return call<ObjectPage>("GET", `${base}/storage?${q}`);
  }
  const query = useInfiniteQuery({
    queryKey: ["objects", project, player, collection, where],
    initialPageParam: 0,
    queryFn: ({ pageParam }) => page(pageParam, 25),
    getNextPageParam: (p) => p.next ?? undefined,
    placeholderData: keepPreviousData,
  });
  const collections = useQuery({
    queryKey: ["objects", project, player, "collections"],
    queryFn: () => call<{ name: string; count: number }[]>("GET", `${base}/collections${player ? `?owner=${player}` : ""}`),
  });
  const owner = useQuery({
    queryKey: ["players", project, "one", player],
    queryFn: async () =>
      (await call<PlayerPage>("GET", `${base}/players?search=${player}&limit=1`)).players[0] as Player | undefined ?? null,
    enabled: !!player,
  });

  const write = (operations: object[]) => call("POST", `${base}/storage`, { operations });
  const set = (o: Portable, if_version?: number) => ({
    op: "set",
    collection: o.collection,
    key: o.key,
    value: o.value,
    owner: player,
    // Permissions of a player's object do not all exist in project data, and vice versa.
    read: !player && o.read === "owner" ? "server" : o.read,
    write: player ? o.write : "server",
    if_version,
  });
  async function reload() {
    await Promise.all([
      client.invalidateQueries({ queryKey: ["objects", project] }),
      client.invalidateQueries({ queryKey: ["audit"] }),
    ]);
  }
  async function exportAll() {
    try {
      const objects: Portable[] = [];
      let before: number | null = 0;
      do {
        const p: ObjectPage = await page(before, 100);
        objects.push(...p.objects.map(({ collection, key, value, read, write }) => ({ collection, key, value, read, write })));
        before = p.next;
      } while (before);
      const url = URL.createObjectURL(new Blob([JSON.stringify({ rustmesh: 1, objects }, null, 2)], { type: "application/json" }));
      const a = document.createElement("a");
      a.href = url;
      a.download = `${player ?? project}.json`;
      a.click();
      URL.revokeObjectURL(url);
    } catch (e) {
      toast(errorText(e));
    }
  }

  const name = player && (owner.data ? playerName(owner.data, t("players.guestAccount")) : player);
  const cell = "px-4 py-2.5 align-top";
  const control = "min-h-10 rounded-md border border-line bg-panel px-3";
  return (
    <>
      <div className="mb-5 flex flex-wrap items-end justify-between gap-3">
        <div>
          <h2 className="text-lg font-semibold break-all">{t("data.scope")}: {name || t("data.project")}</h2>
          <p className="text-soft">{t(player ? "data.playerLead" : "data.projectLead")}</p>
        </div>
        {player && <Button onClick={() => setParams({})}>{t("data.backToProject")}</Button>}
      </div>
      <div className="mb-4 flex flex-wrap gap-3">
        <select value={collection} onChange={(e) => setCollection(e.target.value)} aria-label={t("data.collection")} className={control}>
          <option value="">{t("data.all")}</option>
          {collections.data?.map((c) => <option key={c.name} value={c.name}>{c.name} ({c.count})</option>)}
        </select>
        <div className="flex-1 basis-56">
          <input
            value={typed}
            onChange={(e) => setTyped(e.target.value)}
            aria-label={t("data.where")}
            aria-invalid={badWhere}
            aria-describedby={badWhere ? "where-error" : undefined}
            placeholder={`${t("data.where")}… ${t("data.whereHint")}`}
            spellCheck={false}
            className={`${inputClass} font-mono text-sm`}
          />
          {badWhere && <p id="where-error" className="mt-1 text-sm text-rust">{t("data.badJson")}</p>}
        </div>
        <Button onClick={() => file.current?.click()}>{t("data.import")}</Button>
        <Button onClick={exportAll} disabled={!query.data?.pages[0]?.objects.length}>{t("data.export")}</Button>
        <Button tone="main" onClick={() => setEditing("new")}>{t("data.new")}</Button>
        <input
          ref={file}
          type="file"
          hidden
          accept="application/json,.json"
          onChange={async (e) => {
            const f = e.target.files?.[0];
            e.target.value = "";
            if (!f) return;
            const objects = readExport(await f.text());
            if (objects) setImporting({ name: f.name, objects });
            else toast(t("data.badFile"));
          }}
        />
      </div>
      <Loadable query={query}>
        {({ pages }) => {
          const rows = pages.flatMap((p) => p.objects);
          if (!rows.length) {
            return where || collection ? <Empty title={t("data.none")} /> : <Empty title={t("data.empty")} lead={t("data.emptyLead")} />;
          }
          return (
            <>
              <div className="overflow-x-auto rounded-lg border border-line bg-panel">
                <table className="w-full min-w-[56rem] text-left">
                  <thead className="border-b border-line text-sm text-soft">
                    <tr>
                      <th className={cell}>{t("data.collection")}</th>
                      <th className={cell}>{t("data.key")}</th>
                      <th className={cell}>{t("data.value")}</th>
                      <th className={cell}>{t("data.read")}</th>
                      {player && <th className={cell}>{t("data.write")}</th>}
                      <th className={cell}>{t("data.changed")}</th>
                      <th />
                    </tr>
                  </thead>
                  <tbody className="divide-y divide-line">
                    {rows.map((o) => (
                      <tr key={`${o.collection}/${o.key}`}>
                        <td title={o.collection} className={`${cell} max-w-40 truncate`}>{o.collection}</td>
                        <td title={o.key} className={`${cell} max-w-56 truncate font-medium`}>{o.key}</td>
                        <td className={cell}>
                          <code className="line-clamp-2 max-w-sm font-mono text-[13px] break-all text-soft">{JSON.stringify(o.value).slice(0, 200)}</code>
                        </td>
                        <td className={`${cell} text-sm whitespace-nowrap`}>{t(`data.${o.read}`)}</td>
                        {player && <td className={`${cell} text-sm whitespace-nowrap`}>{t(`data.${o.write}`)}</td>}
                        <td className={`${cell} text-sm whitespace-nowrap tabular-nums text-soft`}>{when(o.updated_at)}</td>
                        <td className="px-2 py-1 text-right whitespace-nowrap">
                          <Button tone="quiet" className="px-2.5 text-sm" onClick={() => setEditing(o)}>{t("data.editDo")}</Button>
                          <Button tone="quiet" className="px-2.5 text-sm" onClick={() => setDeleting(o)}>{t("data.delete")}</Button>
                        </td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
              {query.hasNextPage && (
                <div className="mt-5 text-center">
                  <Button onClick={() => query.fetchNextPage()} disabled={query.isFetchingNextPage}>{t("common.more")}</Button>
                </div>
              )}
            </>
          );
        }}
      </Loadable>

      {editing && (
        <Editor
          object={editing === "new" ? undefined : editing}
          ofPlayer={!!player}
          onClose={() => setEditing(undefined)}
          onSave={async (o, version) => {
            await write([set(o, version)]);
            setEditing(undefined);
            await reload();
            toast(t("data.saved"));
          }}
        />
      )}
      {deleting && (
        <Dialog title={t("data.deleteTitle", { name: `${deleting.collection}/${deleting.key}` })} lead={t("data.deleteLead")} onClose={() => setDeleting(undefined)}>
          <Form
            submit={t("data.delete")}
            tone="danger"
            onCancel={() => setDeleting(undefined)}
            onSubmit={async () => {
              await write([{ op: "delete", collection: deleting.collection, key: deleting.key, owner: player }]);
              setDeleting(undefined);
              await reload();
              toast(t("data.deleted"));
            }}
          />
        </Dialog>
      )}
      {importing && (
        <Dialog
          title={t("data.importTitle", { file: importing.name })}
          lead={t("data.importLead", { count: importing.objects.length })}
          onClose={() => setImporting(undefined)}
        >
          <Form
            submit={t("data.importDo")}
            onCancel={() => setImporting(undefined)}
            onSubmit={async () => {
              const { objects } = importing;
              for (let i = 0; i < objects.length; ) {
                // Up to 100 objects or about 1 MB per request, whichever comes first.
                const ops: object[] = [];
                for (let size = 0; i < objects.length && ops.length < 100; i++) {
                  const op = set(objects[i]!);
                  size += JSON.stringify(op).length;
                  if (ops.length && size > 1e6) break;
                  ops.push(op);
                }
                await write(ops);
              }
              setImporting(undefined);
              await reload();
              toast(t("data.imported", { count: objects.length }));
            }}
          />
        </Dialog>
      )}
    </>
  );
}

function Editor({
  object,
  ofPlayer,
  onClose,
  onSave,
}: {
  object?: StoredObject;
  ofPlayer: boolean;
  onClose: () => void;
  onSave: (o: Portable, version: number) => Promise<void>;
}) {
  const { t } = useTranslation();
  const [text, setText] = useState(() => JSON.stringify(object?.value ?? {}, null, 2));
  const parsed = parse(text);
  const select = (name: "read" | "write", options: Access[], value: Access) => (
    <label className="block">
      <span className="mb-1.5 block font-medium">{t(`data.${name}`)}</span>
      <select name={name} defaultValue={value} className={inputClass}>
        {options.map((o) => <option key={o} value={o}>{t(`data.${o}`)}</option>)}
      </select>
    </label>
  );
  return (
    <Dialog wide title={object ? t("data.edit", { name: `${object.collection}/${object.key}` }) : t("data.new")} onClose={onClose}>
      <Form
        submit={t("common.save")}
        disabled={parsed.bad}
        onCancel={onClose}
        onSubmit={(d) =>
          onSave(
            {
              collection: object?.collection ?? d.collection!,
              key: object?.key ?? d.key!,
              value: parsed.value,
              read: d.read as Access,
              write: (d.write as Access) ?? "server",
            },
            object?.version ?? 0,
          )
        }
      >
        {!object && (
          <div className="grid gap-5 sm:grid-cols-2">
            <Field label={t("data.collection")} name="collection" maxLength={128} autoFocus required />
            <Field label={t("data.key")} name="key" maxLength={128} required />
          </div>
        )}
        <div>
          <label htmlFor="value" className="mb-1.5 block font-medium">{t("data.value")} (JSON)</label>
          <textarea
            id="value"
            rows={12}
            value={text}
            onChange={(e) => setText(e.target.value)}
            spellCheck={false}
            aria-invalid={parsed.bad}
            className={`${inputClass} font-mono text-[13px]`}
          />
          {parsed.bad && <div className="mt-2"><Notice>{t("data.badJson")}</Notice></div>}
        </div>
        <div className="grid gap-5 sm:grid-cols-2">
          {select("read", ofPlayer ? ["owner", "public", "server"] : ["public", "server"], object?.read ?? (ofPlayer ? "owner" : "public"))}
          {ofPlayer && select("write", ["owner", "server"], object?.write ?? "server")}
        </div>
      </Form>
    </Dialog>
  );
}
