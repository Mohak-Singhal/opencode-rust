CREATE TABLE `blob_v2` (
          `id` text PRIMARY KEY,
          `session_id` text,
          `hash` text NOT NULL,
          `mime` text NOT NULL,
          `bytes` integer NOT NULL,
          `name` text,
          `width` integer,
          `height` integer,
          `duration_ms` integer,
          `metadata` text,
          `time_created` integer NOT NULL,
          `time_updated` integer NOT NULL
        );
--> statement-breakpoint
CREATE INDEX `blob_v2_hash_idx` ON `blob_v2` (`hash`);
--> statement-breakpoint
CREATE INDEX `blob_v2_session_idx` ON `blob_v2` (`session_id`,`time_created`) WHERE "blob_v2"."session_id" is not null;
