table "networks" {
  schema = schema.main
  column "network_id" {
    null = true
    type = text
  }
  column "bundle" {
    null = false
    type = text
  }
  primary_key {
    columns = [column.network_id]
  }
}
table "addresses" {
  schema = schema.main
  column "device_id" {
    null = false
    type = text
  }
  column "record" {
    null = false
    type = text
  }
  primary_key {
    columns = [column.device_id]
  }
}
table "identity_meta" {
  schema = schema.main
  column "key" {
    null = true
    type = text
  }
  column "value" {
    null = false
    type = text
  }
  primary_key {
    columns = [column.key]
  }
}
table "invites" {
  schema = schema.main
  column "join_id" {
    null = false
    type = text
  }
  column "invite_hash" {
    null = false
    type = text
  }
  column "epoch" {
    null = false
    type = integer
  }
  column "expires_at_ms" {
    null = false
    type = integer
  }
  column "record" {
    null = false
    type = text
  }
  column "device_id" {
    null = true
    type = text
  }
  column "kind" {
    null = true
    type = text
  }
  column "name" {
    null = true
    type = text
  }
  column "commit_hash" {
    null = true
    type = text
  }
  column "status" {
    null = true
    type = text
  }
  column "admin_id" {
    null = true
    type = text
  }
  column "admin_nonce" {
    null = true
    type = text
  }
  column "joiner_nonce" {
    null = true
    type = text
  }
  column "reason" {
    null = true
    type = text
  }
  column "grant_hash" {
    null = true
    type = text
  }
  primary_key {
    columns = [column.join_id]
  }
  index "invites_invite_hash" {
    unique  = true
    columns = [column.invite_hash]
  }
}
table "ticket_log" {
  schema = schema.main
  column "network_id" {
    null = false
    type = text
  }
  column "author" {
    null = false
    type = text
  }
  column "seq" {
    null = false
    type = integer
  }
  column "prev" {
    null = true
    type = text
  }
  column "hash" {
    null = false
    type = text
  }
  column "created_at_ms" {
    null = false
    type = integer
  }
  column "kind" {
    null = false
    type = text
  }
  column "ticket_id" {
    null = false
    type = text
  }
  column "envelope" {
    null = false
    type = text
  }
  primary_key {
    columns = [column.network_id, column.author, column.seq]
  }
  foreign_key "0" {
    columns     = [column.network_id]
    ref_columns = [table.networks.column.network_id]
    on_update   = NO_ACTION
    on_delete   = NO_ACTION
  }
  index "sqlite_autoindex_ticket_log_2" {
    unique  = true
    columns = [column.network_id, column.hash]
  }
  index "ticket_log_ticket" {
    columns = [column.network_id, column.ticket_id, column.seq]
  }
}
table "ticket_heads" {
  schema = schema.main
  column "network_id" {
    null = false
    type = text
  }
  column "author" {
    null = false
    type = text
  }
  column "max_seq" {
    null = false
    type = integer
  }
  column "head_hash" {
    null = false
    type = text
  }
  primary_key {
    columns = [column.network_id, column.author]
  }
  foreign_key "0" {
    columns     = [column.network_id]
    ref_columns = [table.networks.column.network_id]
    on_update   = NO_ACTION
    on_delete   = NO_ACTION
  }
}
table "tickets" {
  schema = schema.main
  column "network_id" {
    null = false
    type = text
  }
  column "ticket_id" {
    null = false
    type = text
  }
  column "call_ref" {
    null = false
    type = text
  }
  column "title" {
    null = false
    type = text
  }
  column "prompt" {
    null = false
    type = text
  }
  column "target_node" {
    null = false
    type = text
  }
  column "dispatcher" {
    null = false
    type = text
  }
  column "agent" {
    null = false
    type = text
  }
  column "model" {
    null = true
    type = text
  }
  column "effort" {
    null = true
    type = text
  }
  column "cwd" {
    null = false
    type = text
  }
  column "isolation" {
    null = true
    type = text
  }
  column "state" {
    null = false
    type = text
  }
  column "outcome" {
    null = true
    type = text
  }
  column "result_text" {
    null    = false
    type    = text
    default = ""
  }
  column "failure_reason" {
    null = true
    type = text
  }
  column "failure_kind" {
    null = true
    type = text
  }
  column "cancelled_by" {
    null = true
    type = text
  }
  column "cancel_reason" {
    null = true
    type = text
  }
  column "created_at_ms" {
    null = false
    type = integer
  }
  column "updated_at_ms" {
    null = false
    type = integer
  }
  column "finished_at_ms" {
    null = true
    type = integer
  }
  column "terminal_author" {
    null = true
    type = text
  }
  column "terminal_seq" {
    null = true
    type = integer
  }
  primary_key {
    columns = [column.network_id, column.ticket_id]
  }
  foreign_key "0" {
    columns     = [column.network_id]
    ref_columns = [table.networks.column.network_id]
    on_update   = NO_ACTION
    on_delete   = NO_ACTION
  }
  index "tickets_state_updated" {
    columns = [column.network_id, column.state, column.updated_at_ms]
  }
  index "tickets_target_updated" {
    columns = [column.network_id, column.target_node, column.updated_at_ms]
  }
}
table "ticket_runs" {
  schema = schema.main
  column "ticket_id" {
    null = false
    type = text
  }
  column "state" {
    null = false
    type = text
  }
  column "pid" {
    null = true
    type = integer
  }
  column "started_at_ms" {
    null = false
    type = integer
  }
  column "updated_at_ms" {
    null = false
    type = integer
  }
  column "finished_at_ms" {
    null = true
    type = integer
  }
  column "log_bytes" {
    null    = false
    type    = integer
    default = 0
  }
  column "error" {
    null = true
    type = text
  }
  primary_key {
    columns = [column.ticket_id]
  }
}
table "bot_profiles" {
  schema = schema.main
  column "network_id" {
    null = false
    type = text
  }
  column "bot_id" {
    null = false
    type = text
  }
  column "version" {
    null = false
    type = integer
  }
  column "author" {
    null = false
    type = text
  }
  column "profile" {
    null = false
    type = text
  }
  column "updated_at_ms" {
    null = false
    type = integer
  }
  primary_key {
    columns = [column.network_id, column.bot_id]
  }
}
table "bot_turns" {
  schema = schema.main
  column "network_id" {
    null = false
    type = text
  }
  column "bot_id" {
    null = false
    type = text
  }
  column "turn_id" {
    null = false
    type = text
  }
  column "author" {
    null = false
    type = text
  }
  column "call_ref" {
    null = false
    type = text
  }
  column "position" {
    null = false
    type = integer
  }
  column "content" {
    null = false
    type = text
  }
  column "created_at_ms" {
    null = false
    type = integer
  }
  column "reply" {
    null = true
    type = text
  }
  column "failed" {
    null = true
    type = integer
  }
  column "replied_at_ms" {
    null = true
    type = integer
  }
  primary_key {
    columns = [column.network_id, column.bot_id, column.turn_id]
  }
  index "bot_history" {
    columns = [column.network_id, column.bot_id, column.position, column.turn_id]
  }
  index "bot_pending" {
    columns = [column.network_id, column.author, column.replied_at_ms]
  }
}
table "bot_proposals" {
  schema = schema.main
  column "network_id" {
    null = false
    type = text
  }
  column "bot_id" {
    null = false
    type = text
  }
  column "proposal_id" {
    null = false
    type = text
  }
  column "turn_id" {
    null = false
    type = text
  }
  column "ordinal" {
    null = false
    type = integer
  }
  column "draft" {
    null = false
    type = text
  }
  column "decision" {
    null = true
    type = text
  }
  column "decision_ref" {
    null = true
    type = text
  }
  column "ticket_id" {
    null = true
    type = text
  }
  primary_key {
    columns = [column.network_id, column.bot_id, column.proposal_id]
  }
  index "bot_turn_proposals" {
    columns = [column.network_id, column.bot_id, column.turn_id, column.ordinal]
  }
}
table "bot_receipts" {
  schema = schema.main
  column "network_id" {
    null = false
    type = text
  }
  column "bot_id" {
    null = false
    type = text
  }
  column "call_ref" {
    null = false
    type = text
  }
  column "author" {
    null = false
    type = text
  }
  column "fingerprint" {
    null = false
    type = text
  }
  primary_key {
    columns = [column.network_id, column.bot_id, column.call_ref, column.author]
  }
}
schema "main" {
}
