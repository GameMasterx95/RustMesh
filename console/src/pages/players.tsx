import { keepPreviousData, useInfiniteQuery, useQueryClient } from "@tanstack/react-query";
import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { type Player, type PlayerPage, call } from "../api";
import { errorText, when } from "../i18n";
import { Button, Dialog, Empty, Field, Form, Loadable, copyText, inputClass, useToast } from "../ui";

export function Players({ project }: { project: string }) {
  const { t } = useTranslation();
  const client = useQueryClient();
  const toast = useToast();
  const [typed, setTyped] = useState("");
  const [search, setSearch] = useState("");
  const [adding, setAdding] = useState(false);
  const [resetting, setResetting] = useState<Player>();
  const [deleting, setDeleting] = useState<Player>();
  useEffect(() => {
    const timer = setTimeout(() => setSearch(typed.trim()), 250);
    return () => clearTimeout(timer);
  }, [typed]);

  const path = `/projects/${project}/players`;
  const query = useInfiniteQuery({
    queryKey: ["players", project, search],
    initialPageParam: "",
    queryFn: ({ pageParam }) => {
      const q = new URLSearchParams();
      if (search) q.set("search", search);
      if (pageParam) q.set("before", pageParam);
      return call<PlayerPage>("GET", `${path}?${q}`);
    },
    getNextPageParam: (page) => page.next ?? undefined,
    placeholderData: keepPreviousData,
  });

  async function done(message: string) {
    await Promise.all(
      [["players", project], ["project", project], ["projects"], ["audit"]].map((queryKey) =>
        client.invalidateQueries({ queryKey }),
      ),
    );
    toast(t(message));
  }
  async function toggle(p: Player) {
    try {
      await call("PUT", `${path}/${p.id}`, { disabled: !p.disabled });
      await done(p.disabled ? "players.enabled_toast" : "players.disabled_toast");
    } catch (e) {
      toast(errorText(e));
    }
  }

  const add = <Button tone="main" onClick={() => setAdding(true)}>{t("players.new")}</Button>;
  const cell = "px-4 py-2.5";
  return (
    <>
      <div className="mb-4 flex flex-wrap gap-3">
        <input
          type="search"
          value={typed}
          onChange={(e) => setTyped(e.target.value)}
          aria-label={t("players.search")}
          placeholder={t("players.search")}
          className={`${inputClass} flex-1 basis-60 bg-panel`}
        />
        {add}
      </div>
      <Loadable query={query}>
        {({ pages }) => {
          const rows = pages.flatMap((p) => p.players);
          if (!rows.length) {
            return search ? (
              <Empty title={t("players.none", { search })} />
            ) : (
              <Empty title={t("players.empty")} lead={t("players.emptyLead")} />
            );
          }
          return (
            <>
              <div className="overflow-x-auto rounded-lg border border-line bg-panel">
                <table className="w-full min-w-[50rem] text-left">
                  <thead className="border-b border-line text-sm text-soft">
                    <tr>
                      <th className={cell}>{t("players.email")}</th>
                      <th className={cell}>{t("players.username")}</th>
                      <th className={cell}>{t("players.status")}</th>
                      <th className={cell}>{t("players.created")}</th>
                      <th className={cell}>{t("players.lastLogin")}</th>
                      <th />
                    </tr>
                  </thead>
                  <tbody className="divide-y divide-line">
                    {rows.map((p) => (
                      <tr key={p.id}>
                        <td className={`${cell} font-medium break-all`}>{p.email}</td>
                        <td className={cell}>{p.username ?? <span className="text-soft">–</span>}</td>
                        <td className={cell}>
                          <span className={`rounded px-2 py-0.5 text-sm ${p.disabled ? "bg-rust-wash text-rust" : "bg-accent-wash text-accent"}`}>
                            {t(p.disabled ? "players.disabled" : "players.active")}
                          </span>
                        </td>
                        <td className={`${cell} text-sm whitespace-nowrap tabular-nums text-soft`}>{when(p.created_at)}</td>
                        <td className={`${cell} text-sm whitespace-nowrap tabular-nums text-soft`}>{when(p.last_login_at)}</td>
                        <td className="px-2 text-right">
                          <select
                            value=""
                            aria-label={t("players.actions", { email: p.email })}
                            onChange={(e) => {
                              const action = e.target.value;
                              if (action === "copy") void copyText(p.id, e.target).then(() => toast(t("common.copied")));
                              if (action === "toggle") void toggle(p);
                              if (action === "reset") setResetting(p);
                              if (action === "delete") setDeleting(p);
                            }}
                            className="min-h-10 w-12 appearance-none rounded-md bg-transparent text-center text-xl text-soft hover:bg-sunken hover:text-ink"
                          >
                            <option value="" hidden>⋯</option>
                            <option value="copy" className="bg-panel text-base text-ink">{t("players.copyId")}</option>
                            <option value="reset" className="bg-panel text-base text-ink">{t("players.reset")}</option>
                            <option value="toggle" className="bg-panel text-base text-ink">{t(p.disabled ? "players.enable" : "players.disable")}</option>
                            <option value="delete" className="bg-panel text-base text-ink">{t("players.delete")}</option>
                          </select>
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

      {adding && (
        <Dialog title={t("players.new")} onClose={() => setAdding(false)}>
          <Form
            submit={t("players.new")}
            onCancel={() => setAdding(false)}
            onSubmit={async (d) => {
              await call("POST", path, { email: d.email, username: d.username || null, password: d.password });
              setAdding(false);
              await done("players.created_toast");
            }}
          >
            <Field label={t("players.email")} name="email" type="email" autoComplete="off" autoFocus required />
            <Field label={t("players.username")} name="username" optional maxLength={32} autoComplete="off" />
            <Field label={t("players.password")} hint={t("account.newHint")} name="password" type="password" minLength={8} autoComplete="new-password" required />
          </Form>
        </Dialog>
      )}
      {resetting && (
        <Dialog title={t("players.resetTitle", { email: resetting.email })} lead={t("players.resetLead")} onClose={() => setResetting(undefined)}>
          <Form
            submit={t("players.reset")}
            onCancel={() => setResetting(undefined)}
            onSubmit={async (d) => {
              await call("PUT", `${path}/${resetting.id}/password`, { password: d.password });
              setResetting(undefined);
              await done("players.reset_toast");
            }}
          >
            <Field label={t("players.password")} hint={t("account.newHint")} name="password" type="password" minLength={8} autoComplete="new-password" autoFocus required />
          </Form>
        </Dialog>
      )}
      {deleting && (
        <Dialog title={t("players.deleteTitle", { email: deleting.email })} lead={t("players.deleteLead")} onClose={() => setDeleting(undefined)}>
          <Form
            submit={t("players.deleteDo")}
            tone="danger"
            onCancel={() => setDeleting(undefined)}
            onSubmit={async () => {
              await call("DELETE", `${path}/${deleting.id}`);
              setDeleting(undefined);
              await done("players.deleted_toast");
            }}
          />
        </Dialog>
      )}
    </>
  );
}
