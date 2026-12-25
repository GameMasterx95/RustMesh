-- Instance level ------------------------------------------------------------

CREATE TABLE admins (
    id                   uuid PRIMARY KEY,
    username             text NOT NULL,
    password_hash        text NOT NULL,
    must_change_password boolean NOT NULL DEFAULT false,
    created_at           timestamptz NOT NULL DEFAULT now(),
    updated_at           timestamptz NOT NULL DEFAULT now()
);
CREATE UNIQUE INDEX admins_username_key ON admins (lower(username));

CREATE TABLE admin_sessions (
    token_hash bytea PRIMARY KEY,
    admin_id   uuid NOT NULL REFERENCES admins (id) ON DELETE CASCADE,
    created_at timestamptz NOT NULL DEFAULT now(),
    expires_at timestamptz NOT NULL
);
CREATE INDEX admin_sessions_admin_idx ON admin_sessions (admin_id);

-- Entries outlive the project they talk about, so there is no foreign key.
CREATE TABLE audit_log (
    id         bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    at         timestamptz NOT NULL DEFAULT now(),
    actor      text NOT NULL,
    action     text NOT NULL,
    project_id text,
    target     text,
    ip         text
);
CREATE INDEX audit_log_project_idx ON audit_log (project_id, id DESC);

-- Projects --------------------------------------------------------------------

CREATE TABLE projects (
    id                text PRIMARY KEY,
    name              text NOT NULL,
    image             bytea,
    image_type        text,
    registration_open boolean NOT NULL DEFAULT true,
    -- Empty means any website may call the API.
    allowed_origins   text[] NOT NULL DEFAULT '{}',
    created_at        timestamptz NOT NULL DEFAULT now(),
    updated_at        timestamptz NOT NULL DEFAULT now()
);

-- One current key (expires_at IS NULL) plus any still inside their grace period.
CREATE TABLE project_keys (
    key_hash   bytea PRIMARY KEY,
    project_id text NOT NULL REFERENCES projects (id) ON DELETE CASCADE,
    hint       text NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    expires_at timestamptz
);
CREATE UNIQUE INDEX project_keys_current_key ON project_keys (project_id) WHERE expires_at IS NULL;

-- Players -----------------------------------------------------------------------
-- project_id leads every key: rows of one project cannot reference another's.

CREATE TABLE players (
    project_id    text NOT NULL REFERENCES projects (id) ON DELETE CASCADE,
    id            uuid NOT NULL,
    email         text NOT NULL,
    username      text,
    password_hash text NOT NULL,
    disabled      boolean NOT NULL DEFAULT false,
    created_at    timestamptz NOT NULL DEFAULT now(),
    last_login_at timestamptz,
    PRIMARY KEY (project_id, id)
);
CREATE UNIQUE INDEX players_email_key ON players (project_id, lower(email));
CREATE UNIQUE INDEX players_username_key ON players (project_id, lower(username));

CREATE TABLE player_sessions (
    project_id text NOT NULL,
    id         uuid NOT NULL,
    player_id  uuid NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    expires_at timestamptz NOT NULL,
    PRIMARY KEY (project_id, id),
    FOREIGN KEY (project_id, player_id) REFERENCES players (project_id, id) ON DELETE CASCADE
);
CREATE INDEX player_sessions_player_idx ON player_sessions (project_id, player_id);

-- Each refresh token works once. Used ones are kept to detect replays.
CREATE TABLE refresh_tokens (
    project_id text NOT NULL,
    token_hash bytea NOT NULL,
    session_id uuid NOT NULL,
    used_at    timestamptz,
    PRIMARY KEY (project_id, token_hash),
    FOREIGN KEY (project_id, session_id) REFERENCES player_sessions (project_id, id) ON DELETE CASCADE
);
CREATE INDEX refresh_tokens_session_idx ON refresh_tokens (project_id, session_id);
