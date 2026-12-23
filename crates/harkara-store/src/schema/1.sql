CREATE TABLE workspaces (id TEXT PRIMARY KEY, name TEXT NOT NULL);

CREATE TABLE collections (
    id TEXT PRIMARY KEY,
    workspace_id TEXT NOT NULL REFERENCES workspaces ON DELETE CASCADE,
    name TEXT NOT NULL,
    -- Every field except the items, as JSON.
    fields TEXT NOT NULL
);

-- The sidebar reads the columns; `content` is only read when a tab opens.
CREATE TABLE items (
    rowid INTEGER PRIMARY KEY,
    id TEXT NOT NULL UNIQUE,
    collection_id TEXT NOT NULL REFERENCES collections ON DELETE CASCADE,
    parent_id TEXT REFERENCES items (id) ON DELETE CASCADE,
    sort_key REAL NOT NULL,
    is_folder INTEGER NOT NULL,
    name TEXT NOT NULL,
    method TEXT NOT NULL,
    content TEXT NOT NULL
);
CREATE INDEX items_by_parent ON items (collection_id, parent_id, sort_key);

CREATE VIRTUAL TABLE item_search USING fts5 (name, url, body, tokenize = 'trigram');
CREATE TRIGGER items_deleted AFTER DELETE ON items BEGIN
    DELETE FROM item_search WHERE rowid = old.rowid;
END;

CREATE TABLE environments (
    id TEXT PRIMARY KEY,
    workspace_id TEXT NOT NULL REFERENCES workspaces ON DELETE CASCADE,
    name TEXT NOT NULL,
    shared TEXT NOT NULL,
    -- Never exported.
    local TEXT NOT NULL
);

CREATE TABLE history (
    id INTEGER PRIMARY KEY,
    workspace_id TEXT NOT NULL REFERENCES workspaces ON DELETE CASCADE,
    at INTEGER NOT NULL,
    method TEXT NOT NULL,
    url TEXT NOT NULL,
    status INTEGER,
    duration_ms INTEGER NOT NULL,
    request TEXT NOT NULL
);
CREATE INDEX history_by_time ON history (workspace_id, at DESC);

CREATE TABLE tabs (
    workspace_id TEXT NOT NULL REFERENCES workspaces ON DELETE CASCADE,
    position INTEGER NOT NULL,
    content TEXT NOT NULL
);

CREATE TABLE settings (key TEXT PRIMARY KEY, value TEXT NOT NULL);
