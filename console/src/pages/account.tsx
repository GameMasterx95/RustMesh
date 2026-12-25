import { useQueryClient } from "@tanstack/react-query";
import { type ReactNode, useState } from "react";
import { useTranslation } from "react-i18next";
import { Preferences } from "../App";
import { type Me, call } from "../api";
import { Card, Field, Form, Notice, PageHead, useToast } from "../ui";

function Gate({ title, lead, children }: { title: string; lead: string; children: ReactNode }) {
  return (
    <main className="mx-auto flex min-h-dvh w-full max-w-md flex-col justify-center px-5 py-10">
      <div className="mb-8 flex items-center justify-between">
        <p className="flex items-center gap-2.5 text-xl font-semibold tracking-tight">
          <img src="/mark.svg" alt="" className="size-8" /> RustMesh
        </p>
        <Preferences />
      </div>
      <Card>
        <h1 className="text-2xl font-semibold tracking-tight">{title}</h1>
        <p className="mt-1 mb-6 text-soft">{lead}</p>
        {children}
      </Card>
    </main>
  );
}

function InsecureNotice() {
  const { t } = useTranslation();
  return isSecureContext ? null : <Notice>{t("account.insecure")}</Notice>;
}

export function Login() {
  const { t } = useTranslation();
  const client = useQueryClient();
  return (
    <Gate title={t("login.title")} lead={t("login.lead")}>
      <Form
        submit={t("login.submit")}
        onSubmit={async (data) => client.setQueryData(["me"], await call<Me>("POST", "/login", data))}
      >
        <Field label={t("login.username")} name="username" autoComplete="username" autoFocus required />
        <Field label={t("login.password")} name="password" type="password" autoComplete="current-password" required />
        <InsecureNotice />
      </Form>
      <p className="mt-6 border-t border-line pt-4 text-sm text-soft">{t("login.help")}</p>
    </Gate>
  );
}

function AccountForm({ me, submit, first }: { me: Me; submit: string; first?: boolean }) {
  const { t } = useTranslation();
  const client = useQueryClient();
  const toast = useToast();
  const [version, setVersion] = useState(0);
  return (
    <Form
      key={version}
      submit={submit}
      onSubmit={async (data) => {
        client.setQueryData(["me"], await call<Me>("PUT", "/account", data));
        toast(t("common.saved"));
        setVersion((v) => v + 1);
      }}
    >
      <Field label={t("account.username")} name="username" defaultValue={me.admin.username} autoComplete="username" required />
      <Field label={t("account.current")} name="current_password" type="password" autoComplete="current-password" required />
      <Field
        label={t("account.new")}
        hint={t(first ? "account.newHint" : "account.newKeep")}
        name="new_password"
        type="password"
        minLength={8}
        autoComplete="new-password"
        required={first}
      />
      <InsecureNotice />
    </Form>
  );
}

export function FirstPassword({ me }: { me: Me }) {
  const { t } = useTranslation();
  return (
    <Gate title={t("first.title")} lead={t("first.lead")}>
      <AccountForm me={me} submit={t("first.submit")} first />
    </Gate>
  );
}

export function AccountPage({ me }: { me: Me }) {
  const { t } = useTranslation();
  return (
    <div className="max-w-xl">
      <PageHead title={t("account.title")} lead={t("account.lead")} />
      <Card>
        <AccountForm me={me} submit={t("common.save")} />
        <p className="mt-5 text-sm text-soft">{t("account.others")}</p>
      </Card>
    </div>
  );
}
