-- Ways to sign in -------------------------------------------------------------------

-- A method without a row uses the default: email on, everything else off.
CREATE TABLE login_methods (
    project_id text NOT NULL REFERENCES projects (id) ON DELETE CASCADE,
    method     text NOT NULL,
    enabled    boolean NOT NULL,
    -- OAuth client IDs whose tokens are accepted. They are public, not secrets.
    client_ids text[] NOT NULL DEFAULT '{}',
    PRIMARY KEY (project_id, method)
);

ALTER TABLE players
    ALTER COLUMN email DROP NOT NULL,
    ALTER COLUMN password_hash DROP NOT NULL,
    ADD COLUMN display_name text,
    ADD COLUMN avatar_url text,
    ADD COLUMN language text,
    ADD CONSTRAINT players_email_needs_password CHECK ((email IS NULL) = (password_hash IS NULL));

-- Every way a player can prove who they are. A player has at most one per method.
CREATE TABLE player_identities (
    project_id text NOT NULL,
    method     text NOT NULL,
    -- Google: the account id. Guest: digest of the device secret. Email: the player id.
    subject    text NOT NULL,
    player_id  uuid NOT NULL,
    -- Shown to people, e.g. the Google address. Never used to match accounts.
    label      text,
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (project_id, method, subject),
    CONSTRAINT player_identities_one_per_method UNIQUE (project_id, player_id, method),
    FOREIGN KEY (project_id, player_id) REFERENCES players (project_id, id) ON DELETE CASCADE
);

INSERT INTO player_identities (project_id, method, subject, player_id, created_at)
SELECT project_id, 'email', id::text, id, created_at FROM players;

-- Stored objects --------------------------------------------------------------------

-- One sequence for all objects: a deleted and recreated object never repeats a version.
CREATE SEQUENCE object_version;

CREATE TABLE objects (
    project_id text NOT NULL REFERENCES projects (id) ON DELETE CASCADE,
    -- NULL: the object belongs to the project itself.
    owner_id   uuid,
    collection text NOT NULL,
    key        text NOT NULL,
    value      jsonb NOT NULL,
    read       text NOT NULL CHECK (read IN ('owner', 'public', 'server')),
    write      text NOT NULL CHECK (write IN ('owner', 'server')),
    version    bigint NOT NULL DEFAULT nextval('object_version'),
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    CONSTRAINT objects_key UNIQUE NULLS NOT DISTINCT (project_id, owner_id, collection, key),
    CHECK (owner_id IS NOT NULL OR (read <> 'owner' AND write = 'server')),
    CHECK (read <> 'server' OR write = 'server'),
    FOREIGN KEY (project_id, owner_id) REFERENCES players (project_id, id) ON DELETE CASCADE
);
CREATE INDEX objects_owner_idx ON objects (project_id, owner_id, version DESC);
CREATE INDEX objects_collection_idx ON objects (project_id, collection, version DESC);
CREATE INDEX objects_value_idx ON objects USING gin (value jsonb_path_ops);
