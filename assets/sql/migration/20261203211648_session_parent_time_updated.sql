DROP INDEX IF EXISTS `session_v2_parent_idx`;
--> statement-breakpoint
CREATE INDEX `session_v2_parent_time_updated_idx` ON `session_v2` (`parent_id`,`time_updated`);
