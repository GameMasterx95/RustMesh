import { useQuery, useQueryClient } from "@tanstack/react-query";
import { useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { Link, NavLink, useNavigate, useParams } from "react-router";
import { type Me, type Project, call } from "../api";
import { errorText, when } from "../i18n";
import { Button, Card, CopyBox, Dialog, Field, Form, Loadable, Notice, ProjectImage, inputClass, useToast } from "../ui";
import { ActivityList } from "./activity";
import { Data } from "./data";
import { LoginMethods } from "./login";
import { Players } from "./players";
import { KeyDialog } from "./projects";
import { Rooms } from "./rooms";
import { Scripts } from "./scripts";

const tabs = ["overview", "players", "rooms", "data", "scripts", "login", "settings", "activity"] as const;

export function ProjectPage({ me }: { me: Me }) {
  const { t } = useTranslation();
  const { id = "", tab = "overview" } = useParams();
  const query = useQuery({ queryKey: ["project", id], queryFn: () => call<Project>("GET", `/projects/${id}`) });
  return (
    <>
      <Link to="/projects" className="text-soft hover:text-ink">← {t("project.back")}</Link>
      <Loadable query={query}>
        {(p) => (
          <>
            <header className="mt-4 flex items-center gap-4">
              <ProjectImage project={p} className="size-14 shrink-0 rounded-md text-2xl" />
              <h1 className="min-w-0 text-3xl font-semibold tracking-tight break-words">{p.name}</h1>
            </header>
            <nav className="mt-6 mb-6 flex gap-6 overflow-x-auto overflow-y-hidden border-b border-line">
              {tabs.map((name) => (
                <NavLink
                  key={name}
                  to={name === "overview" ? `/projects/${id}` : `/projects/${id}/${name}`}
                  end
                  className={({ isActive }) =>
                    `border-b-2 py-2.5 font-medium whitespace-nowrap ${isActive ? "border-accent text-ink" : "border-transparent text-soft hover:text-ink"}`
                  }
                >
                  {t(`project.${name}`)}
                </NavLink>
              ))}
            </nav>
            {tab === "players" ? (
              <Players project={p.id} />
            ) : tab === "rooms" ? (
              <Rooms project={p.id} />
            ) : tab === "scripts" ? (
              <Scripts project={p.id} />
            ) : tab === "data" ? (
              <Data project={p.id} />
            ) : tab === "login" ? (
              <LoginMethods project={p.id} />
            ) : tab === "settings" ? (
              <Settings project={p} />
            ) : tab === "activity" ? (
              <ActivityList project={p.id} />
            ) : (
              <Overview project={p} me={me} />
            )}
          </>
        )}
      </Loadable>
    </>
  );
}

function Overview({ project, me }: { project: Project; me: Me }) {
  const { t } = useTranslation();
  const server = (me.public_url ?? `${location.protocol}//${location.hostname}:7400`).replace(/\/$/, "");
  const curl = (path: string, body: object) =>
    `curl ${server}/v1/${project.id}/auth/${path} \\\n  -H 'content-type: application/json' \\\n  -d '${JSON.stringify(body)}'`;
  const row = (title: string, hint: string, value: string) => (
    <div>
      <h2 className="font-semibold">{title}</h2>
      <p className="mt-0.5 mb-2 text-sm text-soft">{hint}</p>
      <CopyBox value={value} />
    </div>
  );
  return (
    <div className="grid items-start gap-5 xl:grid-cols-2">
      <Card>
        <div className="grid gap-6">
          {row(t("overview.id"), t("overview.idHint"), project.id)}
          {row(t("overview.server"), t("overview.serverHint"), server)}
          <div>
            <h2 className="font-semibold">{t("overview.key")}</h2>
            <p className="mt-0.5 text-sm text-soft">
              <code className="font-mono text-ink">{project.key_hint}</code>{" "}
              {t("overview.keyHint", { date: when(project.key_created_at) })}
            </p>
          </div>
        </div>
      </Card>
      <Card title={t("overview.try")} lead={t("overview.tryLead")}>
        <div className="grid gap-4">
          <CopyBox multiline value={curl("register", { email: "ana@example.com", username: "ana", password: "change-me-123" })} />
          <h3 className="font-semibold">{t("overview.signIn")}</h3>
          <CopyBox multiline value={curl("login", { login: "ana", password: "change-me-123" })} />
        </div>
      </Card>
    </div>
  );
}

function Settings({ project }: { project: Project }) {
  const { t } = useTranslation();
  const client = useQueryClient();
  const navigate = useNavigate();
  const toast = useToast();
  const file = useRef<HTMLInputElement>(null);
  const [dialog, setDialog] = useState<"rotate" | "delete">();
  const [secret, setSecret] = useState<string>();
  const [typed, setTyped] = useState("");
  const path = `/projects/${project.id}`;

  const reload = () =>
    Promise.all([
      client.invalidateQueries({ queryKey: ["project", project.id] }),
      client.invalidateQueries({ queryKey: ["projects"] }),
      client.invalidateQueries({ queryKey: ["audit"] }),
    ]);
  async function patch(body: object) {
    client.setQueryData(["project", project.id], await call<Project>("PATCH", path, body));
    await reload();
    toast(t("common.saved"));
  }
  async function image(f: File | null) {
    try {
      await (f ? call("PUT", `${path}/image`, f) : call("DELETE", `${path}/image`));
      await reload();
      toast(t("common.saved"));
    } catch (e) {
      toast(errorText(e));
    }
  }

  return (
    <div className="grid max-w-3xl gap-5">
      <Card title={t("settings.general")}>
        <div className="mb-6 flex flex-wrap items-center gap-4">
          <ProjectImage project={project} className="size-20 rounded-md text-3xl" />
          <div>
            <div className="flex flex-wrap gap-2">
              <Button onClick={() => file.current?.click()}>{t("settings.changeImage")}</Button>
              {project.has_image && <Button tone="quiet" onClick={() => image(null)}>{t("settings.removeImage")}</Button>}
            </div>
            <p className="mt-2 text-sm text-soft">{t("settings.imageHint")}</p>
            <input
              ref={file}
              type="file"
              hidden
              accept="image/png,image/jpeg,image/webp"
              onChange={(e) => {
                const f = e.target.files?.[0];
                e.target.value = "";
                if (f) void image(f);
              }}
            />
          </div>
        </div>
        <Form submit={t("common.save")} onSubmit={(d) => patch({ name: d.name })}>
          <Field label={t("projects.name")} name="name" defaultValue={project.name} maxLength={60} required />
        </Form>
      </Card>

      <Card title={t("settings.access")}>
        <Form
          submit={t("common.save")}
          onSubmit={(d) =>
            patch({
              registration_open: d.registration === "on",
              allowed_origins: d.origins!.split(/\s+/).filter(Boolean),
            })
          }
        >
          <label className="flex gap-3">
            <input type="checkbox" name="registration" defaultChecked={project.registration_open} className="mt-1 size-4 shrink-0 accent-(--accent)" />
            <span>
              <span className="font-medium">{t("settings.registration")}</span>
              <span className="block text-sm text-soft">{t("settings.registrationHint")}</span>
            </span>
          </label>
          <div>
            <label htmlFor="origins" className="mb-1.5 block font-medium">{t("settings.origins")}</label>
            <textarea
              id="origins"
              name="origins"
              rows={3}
              spellCheck={false}
              aria-describedby="origins-hint"
              defaultValue={project.allowed_origins.join("\n")}
              className={`${inputClass} font-mono text-sm`}
            />
            <p id="origins-hint" className="mt-1.5 text-sm text-soft">{t("settings.originsHint")}</p>
          </div>
        </Form>
      </Card>

      <Card title={t("settings.key")} lead={t("settings.keyCurrent", { hint: project.key_hint, date: when(project.key_created_at) })}>
        <div className="grid justify-items-start gap-4">
          {project.old_key_expires_at && (
            <Notice tone="calm">{t("settings.keyOld", { date: when(project.old_key_expires_at) })}</Notice>
          )}
          <Button onClick={() => setDialog("rotate")}>{t("settings.rotate")}</Button>
        </div>
      </Card>

      <Card title={t("settings.danger")} lead={t("settings.dangerLead")}>
        <Button tone="danger" onClick={() => setDialog("delete")}>{t("settings.delete")}</Button>
      </Card>

      {dialog === "rotate" && (
        <Dialog title={t("settings.rotateTitle")} onClose={() => setDialog(undefined)}>
          <Form
            submit={t("settings.rotate")}
            onCancel={() => setDialog(undefined)}
            onSubmit={async (d) => {
              const r = await call<{ private_key: string }>("POST", `${path}/key`, {
                password: d.password,
                keep_old: d.mode === "grace",
              });
              setDialog(undefined);
              setSecret(r.private_key);
              void reload();
            }}
          >
            {(["Grace", "Now"] as const).map((mode) => (
              <label key={mode} className="flex gap-3">
                <input type="radio" name="mode" value={mode.toLowerCase()} defaultChecked={mode === "Grace"} className="mt-1 size-4 shrink-0 accent-(--accent)" />
                <span>
                  <span className="font-medium">{t(`settings.rotate${mode}`)}</span>
                  <span className="block text-sm text-soft">{t(`settings.rotate${mode}Hint`)}</span>
                </span>
              </label>
            ))}
            <Field label={t("settings.rotatePassword")} name="password" type="password" autoComplete="current-password" required />
          </Form>
        </Dialog>
      )}
      {secret && <KeyDialog name={project.name} secret={secret} onDone={() => setSecret(undefined)} />}
      {dialog === "delete" && (
        <Dialog title={t("settings.deleteTitle", { name: project.name })} lead={t("settings.dangerLead")} onClose={() => setDialog(undefined)}>
          <Form
            submit={t("settings.delete")}
            tone="danger"
            disabled={typed.trim() !== project.name}
            onCancel={() => setDialog(undefined)}
            onSubmit={async () => {
              await call("DELETE", path, { name: typed });
              await client.invalidateQueries({ queryKey: ["projects"] });
              toast(t("settings.deleted"));
              void navigate("/projects");
            }}
          >
            <Field
              label={t("settings.deleteType", { name: project.name })}
              value={typed}
              onChange={(e) => setTyped(e.target.value)}
              autoComplete="off"
              autoFocus
            />
          </Form>
        </Dialog>
      )}
    </div>
  );
}
