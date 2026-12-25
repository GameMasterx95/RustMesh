import { RustMeshError } from "./error.js";
import { type JoinRequest, type NewRoom, Room, type RoomInfo } from "./room.js";

export * from "./error.js";
export * from "./room.js";

export type MethodName = "email" | "google" | "guest";

export interface Player {
  id: string;
  /** `null` for players without email and password. */
  email: string | null;
  username: string | null;
  display_name: string | null;
  avatar_url: string | null;
  language: string | null;
  disabled: boolean;
  created_at: string;
  last_login_at: string | null;
  methods: { method: MethodName; label: string | null; linked_at: string }[];
}

export type PublicPlayer = Pick<Player, "id" | "username" | "display_name" | "avatar_url">;
export type Profile = Partial<Record<"username" | "display_name" | "avatar_url" | "language", string>>;

export interface StoredObject<T = unknown> {
  collection: string;
  key: string;
  /** `null` for the project's own data. */
  owner: string | null;
  value: T;
  read: "owner" | "public" | "server";
  /** `"server"` means the game cannot change it. */
  write: "owner" | "server";
  version: number;
  created_at: string;
  updated_at: string;
}

export interface SetOptions {
  /** Who may read it. New objects are private (`"owner"`). */
  read?: "owner" | "public";
  /** Write only if this is still the version. `0`: only if it does not exist. */
  ifVersion?: number;
}

export interface ListOptions {
  collection?: string;
  key?: string;
  /** Only objects whose value contains all of this. */
  where?: unknown;
  /** The `next` of the previous page. */
  before?: number;
  limit?: number;
}

export interface Page<T = unknown> {
  objects: StoredObject<T>[];
  next: number | null;
}

export type Operation =
  | ({ op: "set"; collection: string; key: string; value: unknown } & SetOptions)
  | { op: "delete"; collection: string; key: string; ifVersion?: number };

/** Where the session is kept between visits. `localStorage` fits. */
export interface KeyValueStore {
  getItem(key: string): string | null | Promise<string | null>;
  setItem(key: string, value: string): unknown;
  removeItem(key: string): unknown;
}

export interface Options {
  /** Address of the server, e.g. `https://api.example.com`. */
  url: string;
  /** The project ID, `prj_…`. Never the private key. */
  project: string;
  /** Defaults to `localStorage` in browsers and to memory elsewhere. */
  store?: KeyValueStore;
}

interface Session {
  player: Player;
  access_token: string;
  refresh_token: string;
  expires_in: number;
  created: boolean;
}
interface Saved {
  access: string;
  refresh: string;
  /** Milliseconds, on this device's clock. */
  expires: number;
}

function memoryStore(): KeyValueStore {
  const map = new Map<string, string>();
  return {
    getItem: (k) => map.get(k) ?? null,
    setItem: (k, v) => map.set(k, v),
    removeItem: (k) => map.delete(k),
  };
}

function defaultStore(): KeyValueStore {
  try {
    // Throws in some browsers when the player blocks site data.
    if (typeof window !== "undefined" && window.localStorage) return window.localStorage;
  } catch {}
  return memoryStore();
}

const enc = encodeURIComponent;

function objectPath(root: "storage" | "data", collection: string, key: string): string {
  // "." and ".." would be resolved as folders and call something else.
  if (/^\.*$/.test(collection) || /^\.*$/.test(key)) {
    throw new RustMeshError(400, "invalid_name", "collections and keys need more than dots");
  }
  return `/${root}/${enc(collection)}/${enc(key)}`;
}

export class RustMesh {
  readonly #base: string;
  readonly #store: KeyValueStore;
  readonly #sessionKey: string;
  readonly #deviceKey: string;
  #refreshing: Promise<Saved> | undefined;

  /** Called when the session ends for any reason, so the game can show its sign-in screen. */
  onSignedOut: (() => void) | undefined;

  constructor(options: Options) {
    if (!/^prj_[a-z0-9]{20}$/.test(options.project)) {
      throw new TypeError("project must be a RustMesh project ID (prj_…)");
    }
    this.#base = `${options.url.replace(/\/+$/, "")}/v1/${options.project}`;
    this.#store = options.store ?? defaultStore();
    this.#sessionKey = `rustmesh.${options.project}.session`;
    this.#deviceKey = `rustmesh.${options.project}.device`;
  }

  // Requests ---------------------------------------------------------------------

  async #send<T>(method: string, path: string, body?: unknown, token?: string): Promise<T> {
    const headers: Record<string, string> = {};
    if (body !== undefined) headers["content-type"] = "application/json";
    if (token) headers["authorization"] = `Bearer ${token}`;
    let res: Response;
    try {
      const init: RequestInit = { method, headers };
      if (body !== undefined) init.body = JSON.stringify(body);
      res = await fetch(this.#base + path, init);
    } catch {
      throw new RustMeshError(0, "offline", "the server did not answer");
    }
    if (!res.ok) {
      const e = ((await res.json().catch(() => null)) as { error?: { code: string; message: string } } | null)?.error;
      const wait = Number(res.headers.get("retry-after")) || undefined;
      throw new RustMeshError(res.status, e?.code ?? "internal", e?.message ?? res.statusText, wait);
    }
    return res.status === 204 ? (undefined as T) : ((await res.json()) as T);
  }

  async #load(): Promise<Saved | null> {
    try {
      return JSON.parse((await this.#store.getItem(this.#sessionKey)) ?? "null") as Saved | null;
    } catch {
      return null;
    }
  }

  async #save(s: Session): Promise<Saved> {
    const saved = {
      access: s.access_token,
      refresh: s.refresh_token,
      expires: Date.now() + s.expires_in * 1000,
    };
    await this.#store.setItem(this.#sessionKey, JSON.stringify(saved));
    return saved;
  }

  async #forget() {
    await this.#store.removeItem(this.#sessionKey);
    this.onSignedOut?.();
  }

  /** Refresh tokens work once, so only one refresh may run, across browser tabs too. */
  #refresh(stale: string): Promise<Saved> {
    const run = async (): Promise<Saved> => {
      const current = await this.#load();
      if (!current) throw new RustMeshError(401, "not_signed_in", "sign in first");
      if (current.access !== stale) return current; // Another tab already did it.
      try {
        const body = { refresh_token: current.refresh };
        return await this.#save(await this.#send<Session>("POST", "/auth/refresh", body));
      } catch (e) {
        if (e instanceof RustMeshError && e.status === 401) await this.#forget();
        throw e;
      }
    };
    const locks = typeof navigator === "undefined" ? undefined : navigator.locks;
    this.#refreshing ??= (
      locks ? (locks.request(this.#sessionKey, run) as Promise<Saved>) : run()
    ).finally(() => (this.#refreshing = undefined));
    return this.#refreshing;
  }

  async #call<T>(method: string, path: string, body?: unknown): Promise<T> {
    let s = await this.#load();
    if (!s) throw new RustMeshError(401, "not_signed_in", "sign in first");
    if (s.expires - Date.now() < 30_000) s = await this.#refresh(s.access);
    try {
      return await this.#send<T>(method, path, body, s.access);
    } catch (e) {
      // The device's clock may be wrong, so the server has the last word on expiry.
      if (!(e instanceof RustMeshError && e.code === "invalid_token")) throw e;
      s = await this.#refresh(s.access);
      return this.#send<T>(method, path, body, s.access);
    }
  }

  async #enter(path: string, body: unknown): Promise<{ player: Player; created: boolean }> {
    const session = await this.#send<Session>("POST", path, body);
    await this.#save(session);
    return { player: session.player, created: session.created };
  }

  async #device(): Promise<string> {
    let id = await this.#store.getItem(this.#deviceKey);
    if (!id) {
      const bytes = crypto.getRandomValues(new Uint8Array(32));
      id = Array.from(bytes, (b) => b.toString(16).padStart(2, "0")).join("");
      await this.#store.setItem(this.#deviceKey, id);
    }
    return id;
  }

  // Accounts ---------------------------------------------------------------------

  readonly auth = {
    /** Ways to sign in that this project accepts, to draw the right buttons. */
    methods: () =>
      this.#send<{ registration_open: boolean; methods: { method: MethodName; client_ids: string[] }[] }>(
        "GET",
        "/auth/methods",
      ),
    register: (account: { email: string; password: string; username?: string }) =>
      this.#enter("/auth/register", account),
    /** `login` is an email or a username. */
    login: (account: { login: string; password: string }) => this.#enter("/auth/login", account),
    /** Plays without an account, recognised by this device. */
    guest: async () => this.#enter("/auth/guest", { device_id: await this.#device() }),
    /** `idToken` is the credential that "Sign in with Google" gives your game. */
    google: (idToken: string) => this.#enter("/auth/google", { id_token: idToken }),

    linkEmail: (account: { email: string; password: string }) =>
      this.#call<Player>("POST", "/auth/link/email", account),
    linkGoogle: (idToken: string) => this.#call<Player>("POST", "/auth/link/google", { id_token: idToken }),
    linkGuest: async () => this.#call<Player>("POST", "/auth/link/guest", { device_id: await this.#device() }),
    /** Removes a way to sign in. The last one cannot be removed. */
    unlink: (method: MethodName) => this.#call<Player>("DELETE", `/auth/methods/${method}`),

    /** Signs out the player's other devices. */
    changePassword: (current: string, next: string) =>
      this.#call<void>("POST", "/auth/password", { current_password: current, new_password: next }),
    /** Whether a session is saved. The server may still have closed it. */
    isSignedIn: async () => (await this.#load()) !== null,
    logout: async (options: { everywhere?: boolean } = {}) => {
      try {
        await this.#call<void>("POST", "/auth/logout", { everywhere: options.everywhere ?? false });
      } catch (e) {
        // An already closed session is what was asked for.
        if (!(e instanceof RustMeshError && e.status === 401)) throw e;
      }
      if (await this.#load()) await this.#forget();
    },
  };

  readonly players = {
    me: () => this.#call<Player>("GET", "/me"),
    /** Changes only the fields given; an empty text clears one. */
    update: (profile: Profile) => this.#call<Player>("PATCH", "/me", profile),
    get: (id: string) => this.#call<PublicPlayer>("GET", `/players/${enc(id)}`),
  };

  // Data -------------------------------------------------------------------------

  async #get<T>(path: string): Promise<StoredObject<T> | null> {
    try {
      return await this.#call<StoredObject<T>>("GET", path);
    } catch (e) {
      if (e instanceof RustMeshError && e.code === "not_found") return null;
      throw e;
    }
  }

  #list<T>(path: string, options: ListOptions & { owner?: string }): Promise<Page<T>> {
    const q = new URLSearchParams();
    for (const [k, v] of Object.entries(options)) {
      if (v !== undefined) q.set(k, k === "where" ? JSON.stringify(v) : String(v));
    }
    return this.#call<Page<T>>("GET", `${path}?${q}`);
  }

  /** The player's own data, and what others made public. */
  readonly storage = {
    /** `null` if it does not exist or the player may not see it. */
    get: async <T = unknown>(collection: string, key: string, owner?: string) =>
      this.#get<T>(`${objectPath("storage", collection, key)}${owner ? `?owner=${enc(owner)}` : ""}`),
    /** Returns the new version. */
    set: async (collection: string, key: string, value: unknown, options: SetOptions = {}): Promise<number> => {
      const body = { value, read: options.read, if_version: options.ifVersion };
      const path = objectPath("storage", collection, key);
      return (await this.#call<{ version: number }>("PUT", path, body)).version;
    },
    delete: async (collection: string, key: string, options: { ifVersion?: number } = {}) => {
      const q = options.ifVersion === undefined ? "" : `?if_version=${options.ifVersion}`;
      return this.#call<void>("DELETE", `${objectPath("storage", collection, key)}${q}`);
    },
    /** `owner` is a player id, or `"*"` for all players. */
    list: <T = unknown>(options: ListOptions & { owner?: string } = {}) => this.#list<T>("/storage", options),
    /** Applies all the operations or none, up to 100. */
    batch: async (operations: Operation[]) => {
      const list = operations.map(({ ifVersion, ...o }) => ({ ...o, if_version: ifVersion }));
      const body = { operations: list };
      type Result = { collection: string; key: string; version: number | null };
      return (await this.#call<{ results: Result[] }>("POST", "/storage/batch", body)).results;
    },
  };

  async #enterRoom(path: string, body: unknown): Promise<Room> {
    type Entry = { room: RoomInfo; ticket: string; server: string | null };
    const { room, ticket, server } = await this.#call<Entry>("POST", path, body);
    const base = server ? this.#base.replace(/^https?:\/\/[^/]+/, server) : this.#base;
    return Room.open(`${base.replace(/^http/, "ws")}/rooms/socket`, ticket, room);
  }

  /** Calls a function of the project's server script. */
  rpc<T = unknown>(name: string, body: unknown = null): Promise<T> {
    return this.#call<T>("POST", `/rpc/${enc(name)}`, body);
  }

  /** Places where players play together. */
  readonly rooms = {
    /** Creates a room and enters it as its host. */
    create: (options: NewRoom = {}) => this.#enterRoom("/rooms", options),
    /** Enters by the room's id, or with `{ code }`. */
    join: (room: string | JoinRequest) => this.#enterRoom("/rooms/join", typeof room === "string" ? { room } : room),
    /** Public rooms that can be entered, newest first. */
    list: async (options: { where?: Record<string, unknown>; all?: boolean; limit?: number } = {}) => {
      const q = new URLSearchParams();
      if (options.where) q.set("where", JSON.stringify(options.where));
      if (options.all) q.set("all", "true");
      if (options.limit) q.set("limit", String(options.limit));
      return (await this.#call<{ rooms: RoomInfo[] }>("GET", `/rooms?${q}`)).rooms;
    },
  };

  /** The project's public data, read-only for games. */
  readonly data = {
    get: async <T = unknown>(collection: string, key: string) => this.#get<T>(objectPath("data", collection, key)),
    list: <T = unknown>(options: ListOptions = {}) => this.#list<T>("/data", options),
  };
}
