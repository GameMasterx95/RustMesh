import { useQuery, useQueryClient } from "@tanstack/react-query";
import { useState } from "react";
import { useTranslation } from "react-i18next";
import { Link, useNavigate } from "react-router";
import { type Online, type Project, call } from "../api";
import { errorText } from "../i18n";
import { Button, CopyBox, Dialog, Empty, Field, Form, Loadable, Notice, PageHead, ProjectImage, useToast } from "../ui";

export function KeyDialog({ name, secret, onDone }: { name: string; secret: string; onDone: () => void }) {
  const { t } = useTranslation();
  return (
    <Dialog title={t("key.title", { name })} lead={t("key.lead")} onClose={onDone} locked>
      <div className="grid gap-4">
        <CopyBox value={secret} />
        <Notice>{t("key.warning")}</Notice>
        <div className="flex justify-end">
          <Button tone="main" onClick={onDone}>{t("key.done")}</Button>
        </div>
      </div>
    </Dialog>
  );
}

export function ProjectsPage() {
  const { t } = useTranslation();
  const client = useQueryClient();
  const navigate = useNavigate();
  const toast = useToast();
  const [creating, setCreating] = useState(false);
  const [created, setCreated] = useState<{ project: Project; private_key: string }>();
  const query = useQuery({ queryKey: ["projects"], queryFn: () => call<Project[]>("GET", "/projects") });
  const online = useQuery({ queryKey: ["online"], queryFn: () => call<Online>("GET", "/online"), refetchInterval: 5000 });
  const button = <Button tone="main" onClick={() => setCreating(true)}>{t("projects.new")}</Button>;
  return (
    <>
      <PageHead title={t("projects.title")} lead={t("projects.lead")}>
        {!!query.data?.length && button}
      </PageHead>
      <Loadable query={query}>
        {(projects) =>
          projects.length ? (
            <ul className="grid gap-4 sm:grid-cols-2 xl:grid-cols-3">
              {projects.map((p) => (
                <li key={p.id}>
                  <Link to={`/projects/${p.id}`} className="flex items-center gap-4 rounded-lg border border-line bg-panel p-4 transition hover:border-accent">
                    <ProjectImage project={p} className="size-16 shrink-0 rounded-md text-2xl" />
                    <span className="min-w-0">
                      <span className="block truncate text-lg font-semibold">{p.name}</span>
                      <span className="text-soft">
                        {t("projects.players", { count: p.player_count })}
                        {!!online.data?.[p.id]?.players && (
                          <span className="text-accent"> · {t("projects.online", { count: online.data[p.id]!.players })}</span>
                        )}
                      </span>
                    </span>
                  </Link>
                </li>
              ))}
            </ul>
          ) : (
            <Empty title={t("projects.empty")} lead={t("projects.emptyLead")}>{button}</Empty>
          )
        }
      </Loadable>
      {creating && (
        <Dialog title={t("projects.new")} onClose={() => setCreating(false)}>
          <Form
            submit={t("projects.create")}
            onCancel={() => setCreating(false)}
            onSubmit={async (data) => {
              const image = data.image as unknown as File;
              const made = await call<{ project: Project; private_key: string }>("POST", "/projects", { name: data.name });
              // The project exists by now: a bad image must not hide its private key.
              if (image.size) {
                await call("PUT", `/projects/${made.project.id}/image`, image).catch((e) => toast(errorText(e)));
              }
              void client.invalidateQueries({ queryKey: ["projects"] });
              setCreating(false);
              setCreated(made);
            }}
          >
            <Field label={t("projects.name")} hint={t("projects.nameHint")} name="name" maxLength={60} autoFocus required />
            <Field label={t("projects.image")} hint={t("settings.imageHint")} optional name="image" type="file" accept="image/png,image/jpeg,image/webp" />
          </Form>
        </Dialog>
      )}
      {created && (
        <KeyDialog
          name={created.project.name}
          secret={created.private_key}
          onDone={() => navigate(`/projects/${created.project.id}`)}
        />
      )}
    </>
  );
}
