CREATE TABLE `codemode_repl_suspended_run` (
          `session_id` text NOT NULL,
          `run_id` text NOT NULL,
          `snapshot` blob NOT NULL,
          `mode_key` text NOT NULL,
          `build` text NOT NULL,
          `time_updated` integer NOT NULL,
          CONSTRAINT `codemode_repl_suspended_run_pk` PRIMARY KEY(`session_id`, `run_id`),
          CONSTRAINT `fk_codemode_repl_suspended_run_session_id_session_v2_id_fk` FOREIGN KEY (`session_id`) REFERENCES `session_v2`(`id`) ON DELETE CASCADE
        );
--> statement-breakpoint
CREATE INDEX `codemode_repl_suspended_run_session_idx` ON `codemode_repl_suspended_run` (`session_id`);
--> statement-breakpoint
CREATE TABLE `codemode_repl_run_context` (
          `session_id` text NOT NULL,
          `run_id` text NOT NULL,
          `tool_call_id` text NOT NULL,
          `message_id` text NOT NULL,
          `code` text NOT NULL,
          CONSTRAINT `codemode_repl_run_context_pk` PRIMARY KEY(`session_id`, `run_id`),
          CONSTRAINT `fk_codemode_repl_run_context_session_id_session_v2_id_fk` FOREIGN KEY (`session_id`) REFERENCES `session_v2`(`id`) ON DELETE CASCADE
        );
