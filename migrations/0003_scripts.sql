CREATE TABLE script_versions (
    project_id text NOT NULL REFERENCES projects (id) ON DELETE CASCADE,
    version    integer NOT NULL,
    wasm       bytea NOT NULL,
    -- Functions, hooks and kinds of room, as the script described itself when deployed.
    manifest   jsonb NOT NULL,
    note       text,
    created_by text NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (project_id, version)
);

-- NULL: the project runs no script.
ALTER TABLE projects
    ADD COLUMN script_version integer,
    ADD CONSTRAINT projects_script_fkey FOREIGN KEY (id, script_version)
        REFERENCES script_versions (project_id, version);
