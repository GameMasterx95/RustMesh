export type Admin = { id: string; username: string; must_change_password: boolean };
export type Me = { admin: Admin; version: string; public_url: string | null };
export type Project = {
  id: string;
  name: string;
  has_image: boolean;
  registration_open: boolean;
  allowed_origins: string[];
  created_at: string;
  updated_at: string;
  player_count: number;
  key_hint: string;
  key_created_at: string;
  old_key_expires_at: string | null;
};
export type Player = {
  id: string;
  email: string | null;
  username: string | null;
  display_name: string | null;
  methods: { method: MethodName; label: string | null; linked_at: string }[];
  disabled: boolean;
  created_at: string;
  last_login_at: string | null;
};
export type MethodName = "email" | "google" | "guest";
export type LoginMethod = { method: MethodName; enabled: boolean; client_ids: string[] };
export type Access = "owner" | "public" | "server";
export type StoredObject = {
  collection: string;
  key: string;
  owner: string | null;
  value: unknown;
  read: Access;
  write: Access;
  version: number;
  updated_at: string;
};
export type ObjectPage = { objects: StoredObject[]; next: number | null };
export type PlayerPage = { players: Player[]; next: string | null };
export type AuditEntry = {
  id: number;
  at: string;
  actor: string;
  action: string;
  project_id: string | null;
  target: string | null;
  ip: string | null;
};

export class ApiError extends Error {
  constructor(
    readonly status: number,
    readonly code: string,
    message: string,
    readonly retryAfter?: number,
  ) {
    super(message);
  }
}

export async function call<T = void>(method: string, path: string, body?: unknown): Promise<T> {
  const raw = body instanceof Blob;
  let res: Response;
  try {
    res = await fetch(`/api${path}`, {
      method,
      headers: {
        "x-rustmesh-console": "1",
        ...(body !== undefined && !raw ? { "content-type": "application/json" } : {}),
      },
      body: body === undefined ? undefined : raw ? body : JSON.stringify(body),
    });
  } catch {
    throw new ApiError(0, "offline", "the server did not answer");
  }
  if (!res.ok) {
    const e = (await res.json().catch(() => null))?.error;
    const wait = Number(res.headers.get("retry-after")) || undefined;
    throw new ApiError(res.status, e?.code ?? "internal", e?.message ?? res.statusText, wait);
  }
  return res.status === 204 ? (undefined as T) : res.json();
}
