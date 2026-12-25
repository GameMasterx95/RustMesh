import { useQuery, useQueryClient } from "@tanstack/react-query";
import { useTranslation } from "react-i18next";
import { type LoginMethod, type MethodName, call } from "../api";
import { Card, Form, Loadable, inputClass, useToast } from "../ui";

const icons: Record<MethodName, string> = {
  email: "M2 4h16v12H2z M2 5l8 6 8-6",
  google: "M17 10h-7 M17 10a7 7 0 1 1-2.2-5.1",
  guest: "M10 3a3.5 3.5 0 1 1 0 7 3.5 3.5 0 0 1 0-7z M3.5 17c.6-3.4 3-5 6.5-5s5.9 1.6 6.5 5",
};

export function MethodIcon({ method }: { method: MethodName }) {
  return (
    <svg viewBox="0 0 20 20" className="size-4 shrink-0" fill="none" stroke="currentColor" strokeWidth="1.7" aria-hidden>
      <path d={icons[method]} />
    </svg>
  );
}

export function MethodTag({ method, label }: { method: MethodName; label: string | null }) {
  const { t } = useTranslation();
  return (
    <span title={label ?? undefined} className="inline-flex items-center gap-1.5 rounded border border-line px-2 py-0.5 text-sm whitespace-nowrap">
      <MethodIcon method={method} />
      {method === "email" ? t("players.email") : t(`login_tab.${method}`)}
    </span>
  );
}

export function LoginMethods({ project }: { project: string }) {
  const { t } = useTranslation();
  const client = useQueryClient();
  const toast = useToast();
  const path = `/projects/${project}/login`;
  const query = useQuery({ queryKey: ["login", project], queryFn: () => call<LoginMethod[]>("GET", path) });
  return (
    <Loadable query={query}>
      {(methods) => (
        <div className="max-w-3xl">
          <h2 className="text-lg font-semibold">{t("login_tab.title")}</h2>
          <p className="mt-1 mb-5 max-w-[65ch] text-soft">{t("login_tab.lead")}</p>
          <div className="grid gap-4">
            {methods.map((m) => (
              <Card key={m.method}>
                <Form
                  submit={t("common.save")}
                  onSubmit={async (d) => {
                    const list = await call<LoginMethod[]>("PUT", `${path}/${m.method}`, {
                      enabled: d.enabled === "on",
                      client_ids: (d.client_ids ?? "").split(/\s+/).filter(Boolean),
                    });
                    client.setQueryData(["login", project], list);
                    void client.invalidateQueries({ queryKey: ["audit"] });
                    toast(t("common.saved"));
                  }}
                >
                  <label className="flex gap-3">
                    <input type="checkbox" name="enabled" defaultChecked={m.enabled} className="mt-1 size-4 shrink-0 accent-(--accent)" />
                    <span>
                      <span className="flex items-center gap-2 font-semibold">
                        <MethodIcon method={m.method} /> {t(`login_tab.${m.method}`)}
                        <span className={`rounded px-2 py-0.5 text-sm font-normal ${m.enabled ? "bg-accent-wash text-accent" : "bg-sunken text-soft"}`}>
                          {t(m.enabled ? "login_tab.on" : "login_tab.off")}
                        </span>
                      </span>
                      <span className="mt-1 block text-sm text-soft">{t(`login_tab.${m.method}Hint`)}</span>
                    </span>
                  </label>
                  {m.method === "google" && (
                    <div>
                      <label htmlFor="client_ids" className="mb-1.5 block font-medium">{t("login_tab.clientIds")}</label>
                      <textarea
                        id="client_ids"
                        name="client_ids"
                        rows={2}
                        spellCheck={false}
                        aria-describedby="client_ids-hint"
                        defaultValue={m.client_ids.join("\n")}
                        className={`${inputClass} font-mono text-sm`}
                      />
                      <p id="client_ids-hint" className="mt-1.5 text-sm text-soft">{t("login_tab.clientIdsHint")}</p>
                    </div>
                  )}
                </Form>
              </Card>
            ))}
          </div>
        </div>
      )}
    </Loadable>
  );
}
