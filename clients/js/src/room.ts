import { RustMeshError } from "./error.js";

export interface RoomInfo {
  id: string;
  /** Six characters to share with friends. */
  code: string;
  name: string | null;
  /** Set when the project's script runs the room. Then nobody is the host. */
  kind: string | null;
  private: boolean;
  has_password: boolean;
  /** Whether new players may enter. */
  open: boolean;
  players: number;
  max_players: number;
  metadata: Record<string, unknown>;
  reconnect_seconds: number;
  created_at: string;
}

export interface NewRoom {
  name?: string;
  /** 1 to 100; 8 unless you say otherwise. */
  max_players?: number;
  /** Not listed: players enter with the code. */
  private?: boolean;
  password?: string;
  /** Shown in the list, to search by map, mode… */
  metadata?: Record<string, unknown>;
  /** How long a lost player keeps their place. 30 unless you say otherwise. */
  reconnect_seconds?: number;
  /** A kind of room of the project's script, whose rules run on the server. */
  kind?: string;
  /** For the script that runs the room. */
  params?: unknown;
}

/** The players to look for. */
export interface MatchRequest {
  min_players: number;
  max_players: number;
  /** With `min_players` reached, how many seconds to hope for more. 5 unless you say otherwise. */
  patience_seconds?: number;
  /** Players only meet others with exactly the same: mode, map, version… */
  same?: unknown;
  /** Numbers that have to be close, such as a rating. The range can grow with the wait. */
  near?: Record<string, { value: number; within: number; widen_per_second?: number }>;
  /** A kind of room of the project's script. */
  kind?: string;
  /** For the script. Only players with the same meet. */
  params?: unknown;
}

export interface JoinRequest {
  room?: string;
  code?: string;
  password?: string;
}

export interface RoomPlayer {
  /** Short number that identifies the player in this room. */
  slot: number;
  id: string;
  name: string | null;
  avatar_url: string | null;
  host: boolean;
  /** `false` while they are trying to come back. */
  connected: boolean;
}

export interface RoomMessage {
  /** Slot of the sender, set by the server. `0` is the script that runs the room. */
  from: number;
  /** The number you chose for this kind of message. */
  op: number;
  data: Uint8Array;
  /** The data as JSON, for messages sent as values. */
  json<T = any>(): T;
}

export interface RoomEvents {
  message: RoomMessage;
  /** Someone entered. */
  join: RoomPlayer;
  /** Someone lost the connection or came back. */
  player: RoomPlayer;
  leave: { player: RoomPlayer; reason: string };
  /** There is a new host. */
  host: RoomPlayer;
  /** The host changed the shared state. */
  state: Record<string, unknown>;
  /** The host changed the name, metadata or whether it is open. */
  info: RoomInfo;
  reconnecting: void;
  /** Back in the room. Messages sent meanwhile are lost; `state` and `players` are current. */
  reconnected: void;
  /** The end: `left`, `kicked`, `room_closed`, `replaced`, `signed_out`, `rate_limited`, `script_error`, `server_restart` or `lost`. */
  close: string;
  /** The server refused something, e.g. `not_host`. */
  error: RustMeshError;
}

export type Target = "others" | "all" | number;

/** From this close code on, coming back is not possible. */
const FINAL = 4000;
const RESTART = 1012;

/** A place in a room. It reconnects on its own when the connection is lost. */
export class Room {
  info: RoomInfo;
  /** Players inside, by slot. */
  readonly players = new Map<number, RoomPlayer>();
  /** Shared by everyone and changed by the host. */
  state: Record<string, unknown> = {};
  /** This player's slot. */
  slot = 0;
  status: "connecting" | "connected" | "reconnecting" | "closed" = "connecting";
  /** Round trip to the server in milliseconds. */
  ping = 0;

  readonly #url: string;
  #token = "";
  #socket: WebSocket | undefined;
  #listeners = new Map<string, Set<(event: any) => void>>();
  #beat: ReturnType<typeof setInterval> | undefined;
  #waiting = 0;
  #giveUp = 0;
  #attempt = 0;
  #settle: { done: (room: Room) => void; fail: (e: Error) => void } | undefined;

  private constructor(url: string, info: RoomInfo) {
    this.#url = url;
    this.info = info;
  }

  /** @internal Use `mesh.rooms`. */
  static open(url: string, ticket: string, info: RoomInfo): Promise<Room> {
    const room = new Room(url, info);
    return new Promise((done, fail) => {
      room.#settle = { done, fail };
      room.#connect({ type: "join", ticket });
    });
  }

  get me(): RoomPlayer {
    return this.players.get(this.slot)!;
  }

  get isHost(): boolean {
    return this.me?.host ?? false;
  }

  /** Listens to an event and returns a function that stops listening. */
  on<E extends keyof RoomEvents>(event: E, listener: (value: RoomEvents[E]) => void): () => void {
    let set = this.#listeners.get(event);
    if (!set) this.#listeners.set(event, (set = new Set()));
    set.add(listener);
    return () => void set.delete(listener);
  }

  #emit<E extends keyof RoomEvents>(event: E, value: RoomEvents[E]) {
    for (const listener of [...(this.#listeners.get(event) ?? [])]) listener(value);
  }

  /**
   * Sends data to the other players, to all including yourself, or to one slot. Bytes go as
   * they are and anything else as JSON. In a room run by a script, everything goes to the
   * script and nowhere else. Returns `false` if not connected right now.
   */
  send(op: number, data: unknown = new Uint8Array(), to: Target = "others"): boolean {
    if (this.status !== "connected" || this.#socket?.readyState !== 1) return false;
    const body =
      data instanceof ArrayBuffer
        ? new Uint8Array(data)
        : ArrayBuffer.isView(data)
          ? new Uint8Array(data.buffer, data.byteOffset, data.byteLength)
          : new TextEncoder().encode(JSON.stringify(data));
    const frame = new Uint8Array(4 + body.length);
    const head = new DataView(frame.buffer);
    head.setUint16(0, op, true);
    head.setUint16(2, to === "others" ? 0 : to === "all" ? 0xffff : to, true);
    frame.set(body, 4);
    this.#socket.send(frame);
    return true;
  }

  /** Host only. Merges into the shared state; `null` removes a key. */
  setState(changes: Record<string, unknown>) {
    return this.#command({ type: "update", state: changes });
  }

  /** Host only. `open: false` stops new players from entering. */
  update(changes: { name?: string; open?: boolean; metadata?: Record<string, unknown> }) {
    return this.#command({ type: "update", ...changes });
  }

  /** Host only. The player cannot come back. */
  kick(slot: number) {
    return this.#command({ type: "kick", slot });
  }

  /** Leaves for good and frees the place. */
  leave() {
    if (this.status === "closed") return;
    this.#command({ type: "leave" });
    this.#end("left");
  }

  #command(command: object): boolean {
    if (this.#socket?.readyState !== 1) return false;
    this.#socket.send(JSON.stringify(command));
    return true;
  }

  #connect(hello: object) {
    const socket = new WebSocket(this.#url);
    this.#socket = socket;
    socket.binaryType = "arraybuffer";
    socket.onopen = () => socket.send(JSON.stringify(hello));
    socket.onmessage = (e) => {
      if (this.#socket !== socket) return;
      this.#waiting = 0;
      if (typeof e.data === "string") this.#control(JSON.parse(e.data));
      else this.#data(e.data as ArrayBuffer);
    };
    socket.onclose = (e) => {
      if (this.#socket !== socket) return;
      if (e.code >= FINAL) this.#end(e.reason === "not_found" && !this.#settle ? "lost" : e.reason);
      else if (e.code === RESTART) this.#end("server_restart");
      else this.#lost();
    };
    // Followed by onclose, which has what we need.
    socket.onerror = () => {};
  }

  #lost() {
    clearInterval(this.#beat);
    if (this.#settle) return this.#end("offline");
    if (this.status === "connected") {
      this.status = "reconnecting";
      this.#giveUp = Date.now() + this.info.reconnect_seconds * 1000;
      this.#attempt = 0;
      this.#emit("reconnecting", undefined);
    }
    // A listener may have called leave().
    if (this.status !== "reconnecting") return;
    const wait = Math.min(250 * 2 ** this.#attempt++, 3000);
    if (Date.now() + wait > this.#giveUp) return this.#end("lost");
    this.#socket = undefined;
    setTimeout(() => {
      if (this.status !== "reconnecting") return;
      this.#connect({ type: "resume", room: this.info.id, token: this.#token });
    }, wait);
  }

  #end(reason: string) {
    if (this.status === "closed") return;
    this.status = "closed";
    clearInterval(this.#beat);
    const socket = this.#socket;
    this.#socket = undefined;
    socket?.close();
    const settle = this.#settle;
    this.#settle = undefined;
    if (settle) settle.fail(new RustMeshError(0, reason, `could not enter the room: ${reason}`));
    else this.#emit("close", reason);
  }

  #heartbeat() {
    // An unanswered ping finds dead connections that the browser has not noticed. Any
    // message counts as an answer, so a hidden tab with slow timers is not cut by mistake.
    if (this.#waiting && Date.now() - this.#waiting > 9000) {
      const dead = this.#socket;
      this.#socket = undefined;
      dead?.close();
      this.#lost();
    } else if (!this.#waiting) {
      this.#waiting = Date.now();
      this.#command({ type: "ping", t: this.#waiting });
    }
  }

  #data(buffer: ArrayBuffer) {
    const head = new DataView(buffer);
    const data = new Uint8Array(buffer, 4);
    this.#emit("message", {
      op: head.getUint16(0, true),
      from: head.getUint16(2, true),
      data,
      json: () => JSON.parse(new TextDecoder().decode(data)),
    });
  }

  #control(m: any) {
    switch (m.type) {
      case "joined":
      case "resumed": {
        this.slot = m.you;
        this.#token = m.resume_token ?? this.#token;
        this.info = m.room;
        this.state = m.state;
        this.players.clear();
        for (const p of m.players as RoomPlayer[]) this.players.set(p.slot, p);
        this.status = "connected";
        clearInterval(this.#beat);
        this.#waiting = 0;
        this.#beat = setInterval(() => this.#heartbeat(), 5000);
        this.#heartbeat();
        const settle = this.#settle;
        this.#settle = undefined;
        if (settle) settle.done(this);
        else this.#emit("reconnected", undefined);
        break;
      }
      case "player": {
        const known = this.players.has(m.player.slot);
        this.players.set(m.player.slot, m.player);
        this.info = { ...this.info, players: this.players.size };
        this.#emit(known ? "player" : "join", m.player);
        break;
      }
      case "player_left": {
        const player = this.players.get(m.slot);
        this.players.delete(m.slot);
        this.info = { ...this.info, players: this.players.size };
        if (player) this.#emit("leave", { player, reason: m.reason });
        break;
      }
      case "host":
        for (const [slot, p] of this.players) this.players.set(slot, { ...p, host: slot === m.slot });
        if (this.players.has(m.slot)) this.#emit("host", this.players.get(m.slot)!);
        break;
      case "state": {
        const next = { ...this.state };
        for (const [k, v] of Object.entries(m.changes)) {
          if (v === null) delete next[k];
          else next[k] = v;
        }
        this.state = next;
        this.#emit("state", m.changes);
        break;
      }
      case "room":
        this.info = m.room;
        this.#emit("info", m.room);
        break;
      case "pong":
        this.ping = Date.now() - m.t;
        break;
      case "error":
        this.#emit("error", new RustMeshError(400, m.code, m.message));
        break;
    }
  }
}
