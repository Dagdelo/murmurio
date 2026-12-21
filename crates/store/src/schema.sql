CREATE TABLE meta (
    generation TEXT PRIMARY KEY,
    high_water INTEGER NOT NULL DEFAULT 0,
    privacy INTEGER NOT NULL DEFAULT 0,
    mutation INTEGER NOT NULL DEFAULT 0,
    cursor INTEGER NOT NULL DEFAULT 0,
    unavailable INTEGER NOT NULL DEFAULT 0,
    retained INTEGER NOT NULL DEFAULT 0,
    clip_bytes INTEGER NOT NULL DEFAULT 0,
    tier INTEGER NOT NULL,
    target INTEGER NOT NULL DEFAULT 0,
    since INTEGER NOT NULL DEFAULT 0,
    audio_days INTEGER NOT NULL DEFAULT 30,
    raw_floor INTEGER NOT NULL DEFAULT 0,
    last_trim INTEGER NOT NULL DEFAULT 0
) STRICT;

CREATE TABLE turns (
    row_id INTEGER PRIMARY KEY AUTOINCREMENT,
    id TEXT NOT NULL UNIQUE,
    start_ms INTEGER NOT NULL,
    end_ms INTEGER NOT NULL,
    source TEXT NOT NULL,
    source_id TEXT NOT NULL,
    language TEXT NOT NULL,
    revision INTEGER NOT NULL DEFAULT 0,
    text TEXT,
    word_data TEXT,
    tab_data TEXT,
    final_seq INTEGER UNIQUE,
    audio TEXT NOT NULL DEFAULT 'none',
    digest BLOB,
    bytes INTEGER NOT NULL DEFAULT 0
) STRICT;
CREATE INDEX chronological ON turns(start_ms,row_id);
CREATE INDEX by_source ON turns(source_id,start_ms,row_id);
CREATE INDEX by_language ON turns(language,start_ms,row_id);
CREATE INDEX by_audio ON turns(audio,start_ms);
CREATE TABLE removals(id TEXT PRIMARY KEY, bytes INTEGER NOT NULL) STRICT;

CREATE VIRTUAL TABLE words USING fts5(text,content='turns',content_rowid='row_id',
    tokenize='unicode61 remove_diacritics 2');
INSERT INTO words(words,rank) VALUES('secure-delete',1);
CREATE TRIGGER add_words AFTER INSERT ON turns BEGIN
    UPDATE meta SET retained=retained+1;
    INSERT INTO words(rowid,text) VALUES(new.row_id,new.text);
END;
CREATE TRIGGER correct_words AFTER UPDATE OF text ON turns BEGIN
    INSERT INTO words(words,rowid,text) VALUES('delete',old.row_id,old.text);
    INSERT INTO words(rowid,text) VALUES(new.row_id,new.text);
END;
CREATE TRIGGER track_audio AFTER UPDATE OF bytes ON turns WHEN old.bytes=0 BEGIN
    UPDATE meta SET clip_bytes=clip_bytes+new.bytes;
END;
CREATE TRIGGER drop_audio AFTER DELETE ON removals BEGIN
    UPDATE meta SET clip_bytes=clip_bytes-old.bytes;
END;
CREATE TRIGGER remove_words AFTER DELETE ON turns BEGIN
    UPDATE meta SET retained=retained-1;
    INSERT INTO words(words,rowid,text) VALUES('delete',old.row_id,old.text);
END;

CREATE TABLE samples (
    id BLOB PRIMARY KEY,
    at_ms INTEGER NOT NULL,
    series TEXT NOT NULL,
    value REAL
) STRICT;
CREATE INDEX sample_time ON samples(at_ms);
CREATE TABLE rollups (
    at_ms INTEGER NOT NULL,
    minutes INTEGER NOT NULL,
    series TEXT NOT NULL,
    histogram TEXT NOT NULL,
    PRIMARY KEY(at_ms,minutes,series)
) STRICT;
CREATE TABLE dimensions (
    day INTEGER NOT NULL,
    series TEXT NOT NULL,
    PRIMARY KEY(day,series)
) STRICT;
PRAGMA user_version=1;
