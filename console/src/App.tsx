import { useQuery, useQueryClient } from "@tanstack/react-query";
import { useTranslation } from "react-i18next";
import { NavLink, Navigate, Route, Routes } from "react-router";
import { ApiError, type Me, call } from "./api";
import { languages, setLanguage } from "./i18n";
import { AccountPage, FirstPassword, Login } from "./pages/account";
import { ActivityPage } from "./pages/activity";
import { ClusterPage } from "./pages/cluster";
import { DashboardPage } from "./pages/dashboard";
import { ProjectPage } from "./pages/project";
import { ProjectsPage } from "./pages/projects";
import { toggleTheme } from "./theme";
import { Loadable } from "./ui";

export function useMe() {
  return useQuery({
    queryKey: ["me"],
    queryFn: () =>
      call<Me>("GET", "/me").catch((e) => {
        if (e instanceof ApiError && e.status === 401) return null;
        throw e;
      }),
    staleTime: Infinity,
  });
}

export function Preferences() {
  const { t, i18n } = useTranslation();
  return (
    <div className="flex items-center gap-1">
      <select
        aria-label={t("nav.language")}
        value={i18n.language}
        onChange={(e) => setLanguage(e.target.value)}
        className="min-h-10 rounded-md bg-transparent px-2 text-soft hover:text-ink"
      >
        {Object.entries(languages).map(([code, name]) => (
          <option key={code} value={code} className="bg-panel text-ink">{name}</option>
        ))}
      </select>
      <button
        type="button"
        onClick={toggleTheme}
        aria-label={t("nav.theme")}
        title={t("nav.theme")}
        className="grid size-10 place-items-center rounded-md text-soft hover:bg-sunken hover:text-ink"
      >
        <svg viewBox="0 0 20 20" className="size-5" aria-hidden>
          <circle cx="10" cy="10" r="7" fill="none" stroke="currentColor" strokeWidth="1.6" />
          <path d="M10 3a7 7 0 0 1 0 14z" fill="currentColor" />
        </svg>
      </button>
    </div>
  );
}

export function App() {
  const me = useMe();
  return (
    <Loadable query={me}>
      {(m) => (!m ? <Login /> : m.admin.must_change_password ? <FirstPassword me={m} /> : <Shell me={m} />)}
    </Loadable>
  );
}

function Shell({ me }: { me: Me }) {
  const { t } = useTranslation();
  const client = useQueryClient();
  async function signOut() {
    await call("POST", "/logout").catch(() => {});
    client.clear();
    client.setQueryData(["me"], null);
  }
  const link = ({ isActive }: { isActive: boolean }) =>
    `flex min-h-10 items-center rounded-md px-2 font-medium lg:px-3 whitespace-nowrap ${isActive ? "bg-accent-wash text-accent" : "text-soft hover:bg-sunken hover:text-ink"}`;
  return (
    <div className="lg:grid lg:min-h-dvh lg:grid-cols-[15rem_1fr]">
      <aside className="border-line bg-panel max-lg:border-b lg:sticky lg:top-0 lg:flex lg:h-dvh lg:flex-col lg:border-r lg:p-4">
        <div className="flex items-center justify-between px-4 pt-3 lg:px-3 lg:pt-1">
          <p className="flex items-center gap-2.5 text-lg font-semibold tracking-tight">
            <img src="/mark.svg" alt="" className="size-7" /> RustMesh
          </p>
          <div className="flex items-center lg:hidden">
            <Preferences />
            <button
              type="button"
              onClick={signOut}
              aria-label={t("nav.signOut")}
              title={t("nav.signOut")}
              className="grid size-10 place-items-center rounded-md text-soft hover:bg-sunken hover:text-ink"
            >
              <svg viewBox="0 0 20 20" className="size-5" fill="none" stroke="currentColor" strokeWidth="1.6" aria-hidden>
                <path d="M8 3H4v14h4M8 10h9M13.5 6.5 17 10l-3.5 3.5" />
              </svg>
            </button>
          </div>
        </div>
        <nav className="flex overflow-x-auto p-2 max-sm:text-sm lg:gap-1 lg:mt-6 lg:flex-1 lg:flex-col lg:p-0">
          <NavLink to="/dashboard" className={link}>{t("nav.dashboard")}</NavLink>
          {!me.node && <NavLink to="/projects" className={link}>{t("nav.projects")}</NavLink>}
          <NavLink to="/cluster" className={link}>{t("nav.cluster")}</NavLink>
          <NavLink to="/activity" className={link}>{t("nav.activity")}</NavLink>
          <NavLink to="/account" className={link}>{t("nav.account")}</NavLink>
          <button type="button" onClick={signOut} className={`${link({ isActive: false })} max-lg:hidden lg:mt-auto`}>
            {t("nav.signOut")}
          </button>
        </nav>
        <div className="mt-2 hidden items-center justify-between border-t border-line pt-2 lg:flex">
          <Preferences />
          <span className="pr-2 text-sm text-soft">v{me.version}</span>
        </div>
      </aside>
      <main className="mx-auto w-full max-w-6xl min-w-0 px-4 py-7 sm:px-8 lg:py-10">
        <Routes>
          <Route path="/dashboard" element={<DashboardPage me={me} />} />
          <Route path="/cluster" element={<ClusterPage />} />
          <Route path="/projects" element={<ProjectsPage />} />
          <Route path="/projects/:id/:tab?" element={<ProjectPage me={me} />} />
          <Route path="/activity" element={<ActivityPage />} />
          <Route path="/account" element={<AccountPage me={me} />} />
          <Route path="*" element={<Navigate to="/dashboard" replace />} />
        </Routes>
      </main>
    </div>
  );
}
