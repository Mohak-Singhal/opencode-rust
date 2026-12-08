ALTER TABLE `artifact` ADD `visibility` text;
--> statement-breakpoint
ALTER TABLE `artifact` ADD `destination` text;
--> statement-breakpoint
ALTER TABLE `artifact` ADD `manifest` text DEFAULT '{"spa":false,"bindings":[],"crons":[]}' NOT NULL;
--> statement-breakpoint
ALTER TABLE `artifact` ADD `receipt` text;
--> statement-breakpoint
-- Before providers declared audiences, Console's artifacts were its members' and local ones this server's.
UPDATE `artifact` SET `visibility` = 'private' WHERE `provider` = 'console';
--> statement-breakpoint
UPDATE `artifact` SET `visibility` = 'local', `destination` = 'local' WHERE `provider` = 'local';
