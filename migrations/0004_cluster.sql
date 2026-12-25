-- Servers that run rooms for this one.
CREATE TABLE servers (
    id          uuid PRIMARY KEY,
    name        text NOT NULL,
    region      text NOT NULL DEFAULT '',
    -- Where this server reaches it: host:port, over UDP.
    address     text NOT NULL,
    -- Where games reach it.
    public_url  text NOT NULL,
    fingerprint bytea NOT NULL UNIQUE,
    capacity    integer NOT NULL,
    draining    boolean NOT NULL DEFAULT false,
    created_at  timestamptz NOT NULL DEFAULT now()
);

-- At most one row. No row means the defaults.
CREATE TABLE cluster_settings (
    only_row    boolean PRIMARY KEY DEFAULT true CHECK (only_row),
    name        text NOT NULL DEFAULT 'Main',
    region      text NOT NULL DEFAULT '',
    -- Whether the main server runs rooms too, and for how many players.
    hosts       boolean NOT NULL DEFAULT true,
    capacity    integer NOT NULL DEFAULT 10000,
    ping_weight double precision NOT NULL DEFAULT 0.6,
    standby     uuid REFERENCES servers (id) ON DELETE SET NULL,
    automatic   boolean NOT NULL DEFAULT false
);

-- Copying rows to a standby needs a key without NULLs. Versions never repeat.
ALTER TABLE objects ADD PRIMARY KEY (version);
