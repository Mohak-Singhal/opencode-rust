CREATE TABLE `space` (
          `space` text NOT NULL,
          `key` text NOT NULL,
          `value` text,
          `revision` integer NOT NULL,
          CONSTRAINT `space_pk` PRIMARY KEY(`space`, `key`)
        );
--> statement-breakpoint
CREATE INDEX `space_revision_idx` ON `space` (`space`,`revision`);
--> statement-breakpoint
CREATE INDEX `space_live_idx` ON `space` (`space`,`revision`) WHERE "space"."value" is not null;
--> statement-breakpoint
CREATE INDEX `space_tombstone_idx` ON `space` (`space`,`revision`,`value`) WHERE "space"."value" is null;
