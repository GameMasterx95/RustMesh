import { useInfiniteQuery, useQuery } from "@tanstack/react-query";
import { useTranslation } from "react-i18next";
import { type AuditEntry, type Project, call } from "../api";
import { when } from "../i18n";
import { Button, Empty, Loadable, PageHead } from "../ui";

export function ActivityPage() {
  const { t } = useTranslation();
  return (
    <>
      <PageHead title={t("activity.title")} lead={t("activity.lead")} />
      <ActivityList />
    </>
  );
}

export function ActivityList({ project }: { project?: string }) {
  const { t } = useTranslation();
  const projects = useQuery({
    queryKey: ["projects"],
    queryFn: () => call<Project[]>("GET", "/projects"),
    enabled: !project,
  });
  const query = useInfiniteQuery({
    queryKey: ["audit", project],
    initialPageParam: 0,
    queryFn: ({ pageParam }) => {
      const q = new URLSearchParams();
      if (project) q.set("project", project);
      if (pageParam) q.set("before", String(pageParam));
      return call<AuditEntry[]>("GET", `/audit?${q}`);
    },
    getNextPageParam: (page) => (page.length === 50 ? page.at(-1)!.id : undefined),
  });
  const nameOf = (id: string) => projects.data?.find((p) => p.id === id)?.name ?? id;
  const cell = "px-4 py-3 align-top";
  return (
    <Loadable query={query}>
      {({ pages }) => {
        const rows = pages.flat();
        if (!rows.length) return <Empty title={t("activity.empty")} />;
        return (
          <>
            <div className="overflow-x-auto rounded-lg border border-line bg-panel">
              <table className="w-full min-w-[42rem] text-left">
                <thead className="border-b border-line text-sm text-soft">
                  <tr>
                    <th className={cell}>{t("activity.when")}</th>
                    <th className={cell}>{t("activity.who")}</th>
                    <th className={cell}>{t("activity.what")}</th>
                    {!project && <th className={cell}>{t("activity.project")}</th>}
                    <th className={cell}>{t("activity.where")}</th>
                  </tr>
                </thead>
                <tbody className="divide-y divide-line">
                  {rows.map((r) => (
                    <tr key={r.id}>
                      <td className={`${cell} whitespace-nowrap tabular-nums text-soft`}>{when(r.at)}</td>
                      <td className={cell}>{r.actor}</td>
                      <td className={cell}>
                        {t(`actions.${r.action}`, { defaultValue: r.action })}
                        {r.target && <span className="block font-mono text-xs break-all text-soft">{r.target}</span>}
                      </td>
                      {!project && <td className={`${cell} break-all`}>{r.project_id && nameOf(r.project_id)}</td>}
                      <td className={`${cell} font-mono text-sm text-soft`}>{r.ip}</td>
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
  );
}
