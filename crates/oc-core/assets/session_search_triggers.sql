CREATE TRIGGER session_search_message_insert AFTER INSERT ON session_message WHEN NEW.type IN ('user', 'assistant', 'compaction') AND (NEW.type <> 'assistant' OR NOT json_valid(NEW.data) OR json_extract(NEW.data, '$.time.completed') IS NOT NULL) BEGIN DELETE FROM session_search_document WHERE source_id=NEW.id;
 INSERT INTO session_search_document(source_id,session_id,title,summary,user_text,assistant_text)
 SELECT source_id,session_id,title,summary,user_text,assistant_text FROM session_search_source WHERE source_id=NEW.id; END;
CREATE TRIGGER session_search_message_update AFTER UPDATE OF type, data ON session_message WHEN (NEW.type IN ('user', 'assistant', 'compaction') AND (NEW.type <> 'assistant' OR NOT json_valid(NEW.data) OR json_extract(NEW.data, '$.time.completed') IS NOT NULL)) OR (OLD.type IN ('user', 'assistant', 'compaction') AND NEW.type NOT IN ('user', 'assistant', 'compaction')) BEGIN DELETE FROM session_search_document WHERE source_id=NEW.id;
 INSERT INTO session_search_document(source_id,session_id,title,summary,user_text,assistant_text)
 SELECT source_id,session_id,title,summary,user_text,assistant_text FROM session_search_source WHERE source_id=NEW.id; END;
CREATE TRIGGER session_search_message_delete AFTER DELETE ON session_message WHEN OLD.type IN ('user', 'assistant', 'compaction') BEGIN DELETE FROM session_search_document WHERE source_id=OLD.id; END;
CREATE TRIGGER session_search_part_insert AFTER INSERT ON session_part WHEN NEW.type = 'text' AND EXISTS (SELECT 1 FROM session_message AS m WHERE m.id = NEW.message_id AND m.type = 'assistant' AND json_valid(m.data) AND json_extract(m.data, '$.time.completed') IS NOT NULL) BEGIN DELETE FROM session_search_document WHERE source_id=NEW.message_id;
 INSERT INTO session_search_document(source_id,session_id,title,summary,user_text,assistant_text)
 SELECT source_id,session_id,title,summary,user_text,assistant_text FROM session_search_source WHERE source_id=NEW.message_id; END;
CREATE TRIGGER session_search_part_update AFTER UPDATE OF type, data, ordinal ON session_part WHEN (NEW.type = 'text' OR OLD.type = 'text') AND EXISTS (SELECT 1 FROM session_message AS m WHERE m.id = NEW.message_id AND m.type = 'assistant' AND json_valid(m.data) AND json_extract(m.data, '$.time.completed') IS NOT NULL) BEGIN DELETE FROM session_search_document WHERE source_id=NEW.message_id;
 INSERT INTO session_search_document(source_id,session_id,title,summary,user_text,assistant_text)
 SELECT source_id,session_id,title,summary,user_text,assistant_text FROM session_search_source WHERE source_id=NEW.message_id; END;
CREATE TRIGGER session_search_part_delete AFTER DELETE ON session_part WHEN OLD.type = 'text' AND EXISTS(SELECT 1 FROM session_v2 s WHERE s.id=OLD.session_id) AND EXISTS (SELECT 1 FROM session_message AS m WHERE m.id = OLD.message_id AND m.type = 'assistant' AND json_valid(m.data) AND json_extract(m.data, '$.time.completed') IS NOT NULL) BEGIN DELETE FROM session_search_document WHERE source_id=OLD.message_id;
 INSERT INTO session_search_document(source_id,session_id,title,summary,user_text,assistant_text)
 SELECT source_id,session_id,title,summary,user_text,assistant_text FROM session_search_source WHERE source_id=OLD.message_id; END;
CREATE TRIGGER session_search_session_insert AFTER INSERT ON session_v2 WHEN trim(coalesce(NEW.title, '')) <> '' BEGIN DELETE FROM session_search_document WHERE source_id=NEW.id;
 INSERT INTO session_search_document(source_id,session_id,title,summary,user_text,assistant_text)
 SELECT source_id,session_id,title,summary,user_text,assistant_text FROM session_search_source WHERE source_id=NEW.id; END;
CREATE TRIGGER session_search_session_update AFTER UPDATE OF title ON session_v2 WHEN NEW.title IS NOT OLD.title BEGIN DELETE FROM session_search_document WHERE source_id=NEW.id;
 INSERT INTO session_search_document(source_id,session_id,title,summary,user_text,assistant_text)
 SELECT source_id,session_id,title,summary,user_text,assistant_text FROM session_search_source WHERE source_id=NEW.id; END;
CREATE TRIGGER session_search_session_delete AFTER DELETE ON session_v2 BEGIN DELETE FROM session_search_document WHERE source_id=OLD.id; END;
