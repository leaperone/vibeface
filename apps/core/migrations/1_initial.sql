CREATE TABLE `networks` (`network_id` text NULL, `bundle` text NOT NULL, PRIMARY KEY (`network_id`));
CREATE TABLE `addresses` (`device_id` text NOT NULL, `record` text NOT NULL, PRIMARY KEY (`device_id`));
CREATE TABLE `identity_meta` (`key` text NULL, `value` text NOT NULL, PRIMARY KEY (`key`));
CREATE TABLE `invites` (`join_id` text NOT NULL, `invite_hash` text NOT NULL, `epoch` integer NOT NULL, `expires_at_ms` integer NOT NULL, `record` text NOT NULL, `device_id` text NULL, `kind` text NULL, `name` text NULL, `commit_hash` text NULL, `status` text NULL, `admin_id` text NULL, `admin_nonce` text NULL, `joiner_nonce` text NULL, `reason` text NULL, `grant_hash` text NULL, PRIMARY KEY (`join_id`));
CREATE UNIQUE INDEX `invites_invite_hash` ON `invites` (`invite_hash`);
CREATE TABLE `ticket_log` (`network_id` text NOT NULL, `author` text NOT NULL, `seq` integer NOT NULL, `prev` text NULL, `hash` text NOT NULL, `created_at_ms` integer NOT NULL, `kind` text NOT NULL, `ticket_id` text NOT NULL, `envelope` text NOT NULL, PRIMARY KEY (`network_id`, `author`, `seq`), UNIQUE (`network_id`, `hash`), FOREIGN KEY (`network_id`) REFERENCES `networks` (`network_id`) ON UPDATE NO ACTION ON DELETE NO ACTION);
CREATE INDEX `ticket_log_ticket` ON `ticket_log` (`network_id`, `ticket_id`, `seq`);
CREATE TABLE `ticket_heads` (`network_id` text NOT NULL, `author` text NOT NULL, `max_seq` integer NOT NULL, `head_hash` text NOT NULL, PRIMARY KEY (`network_id`, `author`), FOREIGN KEY (`network_id`) REFERENCES `networks` (`network_id`) ON UPDATE NO ACTION ON DELETE NO ACTION);
CREATE TABLE `tickets` (`network_id` text NOT NULL, `ticket_id` text NOT NULL, `call_ref` text NOT NULL, `title` text NOT NULL, `prompt` text NOT NULL, `target_node` text NOT NULL, `dispatcher` text NOT NULL, `agent` text NOT NULL, `model` text NULL, `effort` text NULL, `cwd` text NOT NULL, `isolation` text NULL, `state` text NOT NULL, `outcome` text NULL, `result_text` text NOT NULL DEFAULT '', `failure_reason` text NULL, `failure_kind` text NULL, `cancelled_by` text NULL, `cancel_reason` text NULL, `created_at_ms` integer NOT NULL, `updated_at_ms` integer NOT NULL, `finished_at_ms` integer NULL, `terminal_author` text NULL, `terminal_seq` integer NULL, PRIMARY KEY (`network_id`, `ticket_id`), FOREIGN KEY (`network_id`) REFERENCES `networks` (`network_id`) ON UPDATE NO ACTION ON DELETE NO ACTION);
CREATE INDEX `tickets_state_updated` ON `tickets` (`network_id`, `state`, `updated_at_ms`);
CREATE INDEX `tickets_target_updated` ON `tickets` (`network_id`, `target_node`, `updated_at_ms`);
CREATE TABLE `ticket_runs` (`ticket_id` text NOT NULL, `state` text NOT NULL, `pid` integer NULL, `started_at_ms` integer NOT NULL, `updated_at_ms` integer NOT NULL, `finished_at_ms` integer NULL, `log_bytes` integer NOT NULL DEFAULT 0, `error` text NULL, PRIMARY KEY (`ticket_id`));

CREATE TABLE bot_profiles (
    network_id TEXT NOT NULL, bot_id TEXT NOT NULL, version INTEGER NOT NULL,
    author TEXT NOT NULL, profile TEXT NOT NULL, updated_at_ms INTEGER NOT NULL,
    PRIMARY KEY (network_id, bot_id)
);
CREATE TABLE bot_turns (
    network_id TEXT NOT NULL, bot_id TEXT NOT NULL, turn_id TEXT NOT NULL,
    author TEXT NOT NULL, call_ref TEXT NOT NULL, position INTEGER NOT NULL, content TEXT NOT NULL, created_at_ms INTEGER NOT NULL,
    reply TEXT, failed INTEGER, replied_at_ms INTEGER,
    PRIMARY KEY (network_id, bot_id, turn_id)
);
CREATE INDEX bot_history ON bot_turns (network_id, bot_id, position, turn_id);
CREATE INDEX bot_pending ON bot_turns (network_id, author, replied_at_ms);
CREATE TABLE bot_proposals (
    network_id TEXT NOT NULL, bot_id TEXT NOT NULL, proposal_id TEXT NOT NULL,
    turn_id TEXT NOT NULL, ordinal INTEGER NOT NULL, draft TEXT NOT NULL, decision TEXT, decision_ref TEXT, ticket_id TEXT,
    PRIMARY KEY (network_id, bot_id, proposal_id)
);
CREATE INDEX bot_turn_proposals ON bot_proposals (network_id, bot_id, turn_id, ordinal);
CREATE TABLE bot_receipts (
    network_id TEXT NOT NULL, bot_id TEXT NOT NULL, call_ref TEXT NOT NULL,
    author TEXT NOT NULL, fingerprint TEXT NOT NULL,
    PRIMARY KEY (network_id, bot_id, call_ref, author)
);
