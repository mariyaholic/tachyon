-- migrations/0001.sql (user_version = 1; Tachyon is the first writer of sugu.sqlite)
CREATE TABLE IF NOT EXISTS meta (
  key   TEXT PRIMARY KEY,
  value TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS tachyon_volumes (
  id         INTEGER PRIMARY KEY,
  mount      TEXT NOT NULL UNIQUE,
  serial     INTEGER,
  mode       TEXT NOT NULL CHECK(mode IN ('usn','walk')),
  journal_id INTEGER,
  next_usn   INTEGER NOT NULL DEFAULT 0,
  root_frn   INTEGER,
  indexed_at INTEGER,
  state      TEXT NOT NULL CHECK(state IN ('idle','indexing','stale','error'))
);

CREATE TABLE IF NOT EXISTS tachyon_files (
  volume_id  INTEGER NOT NULL REFERENCES tachyon_volumes(id) ON DELETE CASCADE,
  frn        INTEGER NOT NULL,
  parent_frn INTEGER NOT NULL,
  name       TEXT NOT NULL,
  depth      INTEGER NOT NULL,
  kind       TEXT NOT NULL CHECK(kind IN ('file','dir','link')),
  size       INTEGER,
  mtime      INTEGER,
  attrs      INTEGER NOT NULL DEFAULT 0,
  PRIMARY KEY (volume_id, frn)
) WITHOUT ROWID;

CREATE INDEX IF NOT EXISTS tachyon_files_parent ON tachyon_files(volume_id, parent_frn);
CREATE INDEX IF NOT EXISTS tachyon_files_mtime  ON tachyon_files(mtime DESC) WHERE kind = 'file';
CREATE INDEX IF NOT EXISTS tachyon_files_size   ON tachyon_files(size DESC)  WHERE kind = 'file';

CREATE VIRTUAL TABLE IF NOT EXISTS tachyon_fts USING fts5(
  name, path UNINDEXED, volume_id UNINDEXED, frn UNINDEXED,
  tokenize = "trigram case_sensitive 0"
);

CREATE TABLE IF NOT EXISTS tachyon_events (
  id        INTEGER PRIMARY KEY,
  at        INTEGER NOT NULL,
  volume_id INTEGER REFERENCES tachyon_volumes(id) ON DELETE SET NULL,
  kind      TEXT NOT NULL,
  detail    TEXT NOT NULL DEFAULT ''
);

CREATE TABLE IF NOT EXISTS tachyon_meta (
  key   TEXT PRIMARY KEY,
  value TEXT NOT NULL
) WITHOUT ROWID;

CREATE INDEX IF NOT EXISTS tachyon_events_at ON tachyon_events(at DESC);
