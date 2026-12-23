-- docs/SPEC.md, section 4.1. Versions and runs follow in later phases.

CREATE TABLE users (
    id uuid PRIMARY KEY,
    github_id bigint NOT NULL UNIQUE,
    login text NOT NULL,
    avatar_url text,
    created_at timestamptz NOT NULL DEFAULT now()
);

CREATE TABLE rooms (
    id uuid PRIMARY KEY,
    owner_id uuid NOT NULL REFERENCES users,
    title text NOT NULL,
    language text NOT NULL CHECK (language IN ('python', 'javascript', 'rust')),
    link_epoch int NOT NULL DEFAULT 0,
    created_at timestamptz NOT NULL DEFAULT now(),
    last_active_at timestamptz NOT NULL DEFAULT now(),
    deleted_at timestamptz
);
CREATE INDEX rooms_owner ON rooms (owner_id);

-- People who joined through a link. The owner is in rooms.owner_id.
CREATE TABLE room_members (
    room_id uuid NOT NULL REFERENCES rooms ON DELETE CASCADE,
    user_id uuid NOT NULL REFERENCES users,
    role text NOT NULL CHECK (role IN ('editor', 'viewer')),
    link_epoch int NOT NULL,
    joined_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (room_id, user_id)
);
CREATE INDEX room_members_user ON room_members (user_id);

CREATE TABLE room_state (
    room_id uuid PRIMARY KEY REFERENCES rooms ON DELETE CASCADE,
    state bytea NOT NULL,
    updated_at timestamptz NOT NULL DEFAULT now()
);

CREATE TABLE room_updates (
    id bigserial PRIMARY KEY,
    room_id uuid NOT NULL REFERENCES rooms ON DELETE CASCADE,
    payload bytea NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX room_updates_room ON room_updates (room_id, id);
