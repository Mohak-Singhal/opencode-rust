-- External-content FTS5 layout used by the v2.4.2 fallback on older SQLite.
-- Unlike the compact layout, this keeps the original text for FTS5 deletes.
CREATE TABLE session_search_document (
  id INTEGER PRIMARY KEY, source_id TEXT NOT NULL UNIQUE, session_id TEXT NOT NULL,
  title TEXT, summary TEXT, user_text TEXT, assistant_text TEXT
);
CREATE VIRTUAL TABLE session_search USING fts5(
  title, summary, user_text, assistant_text,
  content='session_search_document', content_rowid='id',
  tokenize='porter unicode61 remove_diacritics 2'
);
CREATE TRIGGER session_search_document_insert AFTER INSERT ON session_search_document BEGIN
  INSERT INTO session_search (rowid,title,summary,user_text,assistant_text)
  VALUES (NEW.id,NEW.title,NEW.summary,NEW.user_text,NEW.assistant_text);
END;
CREATE TRIGGER session_search_document_delete AFTER DELETE ON session_search_document BEGIN
  INSERT INTO session_search (session_search,rowid,title,summary,user_text,assistant_text)
  VALUES ('delete',OLD.id,OLD.title,OLD.summary,OLD.user_text,OLD.assistant_text);
END;
