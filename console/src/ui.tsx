import {
  type ButtonHTMLAttributes,
  type FormEvent,
  type InputHTMLAttributes,
  type ReactNode,
  createContext,
  useContext,
  useEffect,
  useId,
  useRef,
  useState,
} from "react";
import { useTranslation } from "react-i18next";
import type { Project } from "./api";
import { errorText } from "./i18n";

const tones = {
  main: "bg-accent text-accent-ink hover:brightness-110",
  plain: "border border-line bg-panel hover:bg-sunken",
  quiet: "text-soft hover:bg-sunken hover:text-ink",
  danger: "bg-rust-wash text-rust hover:brightness-95",
};

export function Button({
  tone = "plain",
  className = "",
  ...p
}: ButtonHTMLAttributes<HTMLButtonElement> & { tone?: keyof typeof tones }) {
  return (
    <button
      type="button"
      {...p}
      className={`inline-flex min-h-10 items-center justify-center gap-2 rounded-md px-4 font-medium transition disabled:opacity-50 ${tones[tone]} ${className}`}
    />
  );
}

export const inputClass =
  "w-full min-h-10 rounded-md border border-line bg-sunken px-3 py-2 text-ink placeholder:text-soft";

export function Field({
  label,
  hint,
  optional,
  ...p
}: InputHTMLAttributes<HTMLInputElement> & { label: string; hint?: string; optional?: boolean }) {
  const id = useId();
  const { t } = useTranslation();
  return (
    <div>
      <label htmlFor={id} className="mb-1.5 block font-medium">
        {label}
        {optional && <span className="font-normal text-soft"> ({t("common.optional")})</span>}
      </label>
      <input id={id} aria-describedby={hint ? `${id}-h` : undefined} {...p} className={inputClass} />
      {hint && <p id={`${id}-h`} className="mt-1.5 text-sm text-soft">{hint}</p>}
    </div>
  );
}

export function Notice({ children, tone = "rust" }: { children: ReactNode; tone?: "rust" | "calm" }) {
  const look = tone === "rust" ? "bg-rust-wash text-rust" : "bg-accent-wash text-ink";
  return <p role={tone === "rust" ? "alert" : undefined} className={`rounded-md px-3 py-2.5 text-sm ${look}`}>{children}</p>;
}

/** A form that shows its own server error and blocks double submits. */
export function Form({
  submit,
  tone = "main",
  onSubmit,
  onCancel,
  children,
  disabled,
}: {
  submit: string;
  tone?: "main" | "danger";
  onSubmit: (data: Record<string, string>) => Promise<unknown>;
  onCancel?: () => void;
  children?: ReactNode;
  disabled?: boolean;
}) {
  const { t } = useTranslation();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<unknown>();
  async function go(e: FormEvent<HTMLFormElement>) {
    e.preventDefault();
    const data = Object.fromEntries(new FormData(e.currentTarget)) as Record<string, string>;
    setBusy(true);
    setError(undefined);
    try {
      await onSubmit(data);
    } catch (err) {
      setError(err);
    } finally {
      setBusy(false);
    }
  }
  return (
    <form onSubmit={go} className="grid gap-5">
      {children}
      {error !== undefined && <Notice>{errorText(error)}</Notice>}
      <div className="flex flex-wrap justify-end gap-2">
        {onCancel && <Button tone="quiet" onClick={onCancel}>{t("common.cancel")}</Button>}
        <Button type="submit" tone={tone} disabled={busy || disabled}>{submit}</Button>
      </div>
    </form>
  );
}

export function Dialog({
  title,
  lead,
  onClose,
  children,
  locked,
  wide,
}: {
  title: string;
  lead?: string;
  onClose: () => void;
  children: ReactNode;
  /** Escape does not close it: used when closing would lose something. */
  locked?: boolean;
  wide?: boolean;
}) {
  const ref = useRef<HTMLDialogElement>(null);
  const id = useId();
  useEffect(() => {
    const d = ref.current!;
    if (!d.open) d.showModal();
    return () => d.close();
  }, []);
  return (
    <dialog
      ref={ref}
      aria-labelledby={id}
      onCancel={(e) => {
        e.preventDefault();
        if (!locked) onClose();
      }}
      className={`${wide ? "w-[min(46rem,calc(100vw-2rem))]" : "w-[min(30rem,calc(100vw-2rem))]"} rounded-lg bg-panel p-6 text-ink shadow-2xl`}
    >
      <h2 id={id} className="text-xl font-semibold break-words">{title}</h2>
      {lead && <p className="mt-1.5 text-soft">{lead}</p>}
      <div className="mt-5">{children}</div>
    </dialog>
  );
}

const ToastContext = createContext<(text: string) => void>(() => {});
export const useToast = () => useContext(ToastContext);

export function Toasts({ children }: { children: ReactNode }) {
  const [toast, setToast] = useState<{ text: string; n: number }>();
  useEffect(() => {
    if (!toast) return;
    const timer = setTimeout(() => setToast(undefined), 3500);
    return () => clearTimeout(timer);
  }, [toast]);
  return (
    <ToastContext value={(text) => setToast({ text, n: Date.now() })}>
      {children}
      <div aria-live="polite" className="pointer-events-none fixed inset-x-4 bottom-5 z-50 flex justify-center">
        {toast && <p className="rounded-md bg-ink px-4 py-2.5 text-page shadow-lg">{toast.text}</p>}
      </div>
    </ToastContext>
  );
}

/** Works without HTTPS too, where the clipboard API does not exist. */
export async function copyText(text: string, near: Element) {
  if (navigator.clipboard) return navigator.clipboard.writeText(text);
  const area = document.createElement("textarea");
  area.value = text;
  (near.closest("dialog") ?? document.body).append(area);
  area.select();
  document.execCommand("copy");
  area.remove();
}

export function CopyBox({ value, multiline }: { value: string; multiline?: boolean }) {
  const { t } = useTranslation();
  const [done, setDone] = useState(false);
  useEffect(() => {
    if (!done) return;
    const timer = setTimeout(() => setDone(false), 2000);
    return () => clearTimeout(timer);
  }, [done]);
  return (
    <div className={`flex gap-2 rounded-md border border-line bg-sunken p-1.5 pl-3 ${multiline ? "items-start" : "items-center"}`}>
      <code className={`min-w-0 flex-1 py-1.5 font-mono text-[13px] ${multiline ? "overflow-x-auto whitespace-pre" : "break-all"}`}>
        {value}
      </code>
      <Button
        className="min-h-8 shrink-0 px-3 text-sm"
        onClick={(e) => void copyText(value, e.currentTarget).then(() => setDone(true))}
      >
        {done ? t("common.copied") : t("common.copy")}
      </Button>
    </div>
  );
}

export function Card({ title, lead, children }: { title?: string; lead?: string; children: ReactNode }) {
  return (
    <section className="rounded-lg border border-line bg-panel p-5 sm:p-6">
      {title && <h2 className="text-lg font-semibold">{title}</h2>}
      {lead && <p className="mt-1 max-w-[65ch] text-soft">{lead}</p>}
      <div className={title ? "mt-5" : ""}>{children}</div>
    </section>
  );
}

export function PageHead({ title, lead, children }: { title: string; lead?: string; children?: ReactNode }) {
  return (
    <header className="mb-7 flex flex-wrap items-end justify-between gap-4">
      <div>
        <h1 className="text-3xl font-semibold tracking-tight">{title}</h1>
        {lead && <p className="mt-1.5 max-w-[60ch] text-soft">{lead}</p>}
      </div>
      {children}
    </header>
  );
}

export function Empty({ title, lead, children }: { title: string; lead?: string; children?: ReactNode }) {
  return (
    <div className="rounded-lg border border-dashed border-line px-6 py-14 text-center">
      <p className="text-lg font-semibold">{title}</p>
      {lead && <p className="mt-1 text-soft">{lead}</p>}
      {children && <div className="mt-5">{children}</div>}
    </div>
  );
}

/** Loading and error states shared by every query. */
export function Loadable<T>({
  query,
  children,
}: {
  query: { data: T | undefined; error: unknown; refetch: () => unknown };
  children: (data: T) => ReactNode;
}) {
  const { t } = useTranslation();
  if (query.data !== undefined) return children(query.data);
  if (!query.error) return <p className="py-14 text-center text-soft">{t("common.loading")}</p>;
  return (
    <Empty title={t("common.error")} lead={errorText(query.error)}>
      <Button onClick={() => query.refetch()}>{t("common.retry")}</Button>
    </Empty>
  );
}

export function ProjectImage({ project, className }: { project: Project; className: string }) {
  if (project.has_image) {
    const src = `/api/projects/${project.id}/image?v=${encodeURIComponent(project.updated_at)}`;
    return <img src={src} alt="" className={`object-cover ${className}`} />;
  }
  return (
    <span aria-hidden className={`grid place-items-center bg-accent-wash font-semibold text-accent ${className}`}>
      {[...project.name][0]?.toUpperCase()}
    </span>
  );
}
