export type Admin = { id: string; username: string; must_change_password: boolean };
export type Me = { admin: Admin; version: string; public_url: string | null; node: boolean };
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
export type Online = Record<string, { players: number; rooms: number }>;
export type Room = {
  id: string;
  code: string;
  name: string | null;
  kind: string | null;
  private: boolean;
  has_password: boolean;
  open: boolean;
  players: number;
  max_players: number;
  metadata: Record<string, unknown>;
  created_at: string;
  /** Name of the server that runs it. */
  server: string;
  members: { slot: number; id: string; name: string | null; host: boolean; connected: boolean }[];
};
export type ScriptVersion = {
  version: number;
  manifest: { functions: string[]; hooks: string[]; rooms: { kind: string; tick_rate: number }[] };
  bytes: number;
  note: string | null;
  created_by: string;
  created_at: string;
  active: boolean;
};
export type LogEntry = {
  seq: number;
  at: string;
  level: "debug" | "info" | "warn" | "error";
  source: string;
  message: string;
};
export type ClusterServer = {
  id: string;
  name: string;
  region: string;
  address: string;
  public_url: string;
  capacity: number;
  draining: boolean;
  up: boolean;
  problem: string | null;
  players: number;
  rooms: number;
  ping_ms: number | null;
  cpu?: number;
  memory?: number;
  memory_total?: number;
  version?: string;
  copy?: { ready: boolean; error: string | null } | null;
};
export type ClusterMain = {
  role: "main";
  serving: boolean;
  replaced: boolean;
  key: string;
  settings: {
    name: string;
    region: string;
    hosts: boolean;
    capacity: number;
    ping_weight: number;
    standby: string | null;
    automatic: boolean;
  };
  servers: ClusterServer[];
  behind_bytes: number | null;
  players: number;
  rooms: number;
};
export type ClusterNode = {
  role: "node";
  main: string;
  silent_seconds: number;
  standby: { ready: boolean; error: string | null } | null;
  automatic: boolean;
};
export type Sample = {
  t: number;
  cpu: number;
  cpu_self: number;
  memory: number;
  memory_self: number;
  received: number;
  sent: number;
  online: number;
  rooms: number;
  messages: number;
};
type Service = { ok: boolean; ms: number };
export type Dashboard = {
  machine: { cores: number; memory_total: number; disk_total: number; disk_used: number; uptime_seconds: number; congestion_control: string };
  samples: Sample[];
  database: Service;
  cache: Service;
};
export type Totals = {
  projects: number;
  players: number;
  new_players: number;
  active_players: number;
  objects: number;
  database_bytes: number;
};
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
