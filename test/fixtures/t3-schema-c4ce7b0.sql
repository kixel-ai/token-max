-- Synthetic subset of T3 c4ce7b0's V2 projection columns consumed by the adapter, with
-- every index a database migrated through T3 649aa65 (migration 146) has over only these
-- columns, copied verbatim, so query plans match a real database. T3 drops and adds indexes
-- between revisions, so a new pin re-copies them from a migrated database, not from the
-- migrations that create them.
CREATE TABLE effect_sql_migrations(
      migration_id INTEGER PRIMARY KEY NOT NULL,
      created_at DATETIME NOT NULL DEFAULT CURRENT_TIMESTAMP,
      name VARCHAR(255) NOT NULL
    );
CREATE TABLE orchestration_events(sequence INTEGER PRIMARY KEY,aggregate_kind TEXT,application_event_version INTEGER,stream_id TEXT,event_type TEXT,occurred_at TEXT,payload_json TEXT);
CREATE TABLE orchestration_v2_projection_provider_threads(provider_thread_id TEXT PRIMARY KEY,thread_id TEXT,driver TEXT,provider_instance_id TEXT,updated_at TEXT,payload_json TEXT);
CREATE TABLE orchestration_v2_projection_provider_turns(provider_turn_id TEXT PRIMARY KEY,thread_id TEXT,provider_thread_id TEXT,run_attempt_id TEXT,status TEXT,started_at TEXT,completed_at TEXT,payload_json TEXT,ordinal INTEGER NOT NULL);
CREATE TABLE orchestration_v2_projection_run_attempts(attempt_id TEXT PRIMARY KEY,thread_id TEXT,provider_thread_id TEXT,run_id TEXT,provider_instance_id TEXT,payload_json TEXT);
CREATE TABLE orchestration_v2_projection_runs(run_id TEXT PRIMARY KEY,thread_id TEXT,ordinal INTEGER,status TEXT,payload_json TEXT);
CREATE TABLE orchestration_v2_projection_messages(message_id TEXT PRIMARY KEY,thread_id TEXT,payload_json TEXT);
CREATE TABLE orchestration_v2_projection_threads(thread_id TEXT PRIMARY KEY,provider_instance_id TEXT,active_provider_thread_id TEXT,updated_at TEXT,archived_at TEXT,deleted_at TEXT,payload_json TEXT);
CREATE TABLE orchestration_v2_projection_runtime_requests(runtime_request_id TEXT PRIMARY KEY,thread_id TEXT,status TEXT,payload_json TEXT);
CREATE TABLE orchestration_v2_projection_context_transfers(context_transfer_id TEXT PRIMARY KEY,target_thread_id TEXT,type TEXT,status TEXT,payload_json TEXT);
CREATE TABLE orchestration_v2_projection_turn_items(turn_item_id TEXT PRIMARY KEY,thread_id TEXT,provider_turn_id TEXT,type TEXT,status TEXT,payload_json TEXT,updated_at TEXT,run_id TEXT,ordinal INTEGER NOT NULL);
CREATE TABLE orchestration_v2_projection_metadata(projection_name TEXT PRIMARY KEY,schema_version INTEGER,last_sequence INTEGER,updated_at TEXT);
CREATE INDEX idx_orch_events_stream_sequence ON orchestration_events(aggregate_kind, stream_id, sequence);
CREATE INDEX idx_orchestration_events_agent_stream_sequence ON orchestration_events(stream_id, sequence) WHERE application_event_version = 2 AND aggregate_kind = 'thread';
CREATE INDEX idx_orchestration_events_application_high_water ON orchestration_events(sequence) WHERE aggregate_kind = 'project' OR (application_event_version = 2 AND aggregate_kind = 'thread');
CREATE INDEX idx_orchestration_events_application_sequence ON orchestration_events(application_event_version, sequence);
CREATE INDEX orchestration_events_v2_created_threads_idx ON orchestration_events(stream_id) WHERE application_event_version = 2 AND aggregate_kind = 'thread' AND event_type = 'thread.created';
CREATE INDEX orchestration_v2_projection_provider_threads_pending_tasks_idx ON orchestration_v2_projection_provider_threads(thread_id) WHERE CASE WHEN json_valid(payload_json) THEN json_array_length(payload_json, '$.pendingBackgroundTasks') > 0 ELSE 0 END;
CREATE INDEX orchestration_v2_projection_provider_threads_thread_idx ON orchestration_v2_projection_provider_threads(thread_id);
CREATE INDEX orchestration_v2_projection_provider_turns_attempt_idx ON orchestration_v2_projection_provider_turns(run_attempt_id);
CREATE INDEX orchestration_v2_projection_provider_turns_thread_idx ON orchestration_v2_projection_provider_turns(thread_id);
CREATE UNIQUE INDEX orchestration_v2_projection_provider_turns_thread_ordinal_idx ON orchestration_v2_projection_provider_turns(provider_thread_id, ordinal);
CREATE INDEX orchestration_v2_provider_turns_codex_native_id_idx ON orchestration_v2_projection_provider_turns (json_extract(payload_json, '$.nativeTurnRef.nativeId')) WHERE json_extract(payload_json, '$.nativeTurnRef.driver') = 'codex';
CREATE INDEX orchestration_v2_projection_run_attempts_thread_idx ON orchestration_v2_projection_run_attempts(thread_id, run_id);
CREATE INDEX orchestration_v2_projection_runs_delegated_delivery_idx ON orchestration_v2_projection_runs(thread_id) WHERE CASE WHEN json_valid(payload_json) THEN json_type(payload_json, '$.delegatedCompletion.delivery') = 'object' ELSE 0 END;
CREATE INDEX orchestration_v2_projection_runs_delegated_task_idx ON orchestration_v2_projection_runs(thread_id, json_extract(payload_json, '$.delegatedTaskId')) WHERE json_valid(payload_json) AND json_extract(payload_json, '$.delegatedTaskId') IS NOT NULL;
CREATE INDEX orchestration_v2_projection_runs_hidden_items_idx ON orchestration_v2_projection_runs(thread_id, status, run_id) WHERE status IN ('rolled_back', 'queued', 'cancelled');
CREATE INDEX orchestration_v2_projection_runs_recovery_idx ON orchestration_v2_projection_runs(status, thread_id) WHERE status IN ('queued', 'preparing', 'starting', 'running', 'waiting');
CREATE INDEX orchestration_v2_projection_runs_restart_continuation_idx ON orchestration_v2_projection_runs(thread_id, json_extract(payload_json, '$.restartContinuationOfRunId'), ordinal) WHERE json_valid(payload_json) AND json_extract(payload_json, '$.restartContinuationOfRunId') IS NOT NULL;
CREATE INDEX orchestration_v2_projection_runs_run_status_idx ON orchestration_v2_projection_runs(run_id, status);
CREATE INDEX orchestration_v2_projection_runs_scheduled_prompt_idx ON orchestration_v2_projection_runs(thread_id, json_extract(payload_json, '$.userMessageId'), ordinal) WHERE json_valid(payload_json) AND json_extract(payload_json, '$.userMessageId') GLOB 'scheduled-task-message:*';
CREATE UNIQUE INDEX orchestration_v2_projection_runs_thread_ordinal_idx ON orchestration_v2_projection_runs(thread_id, ordinal);
CREATE INDEX orchestration_v2_projection_runs_thread_status_idx ON orchestration_v2_projection_runs(thread_id, status);
CREATE INDEX orchestration_v2_projection_threads_issues_idx ON orchestration_v2_projection_threads(updated_at DESC, thread_id ASC) WHERE deleted_at IS NULL AND (CASE WHEN json_valid(payload_json) THEN json_type(payload_json, '$.issues[0]') END) IS NOT NULL;
CREATE INDEX orchestration_v2_projection_threads_limit_recovery_wake_idx ON orchestration_v2_projection_threads(CASE WHEN json_valid(payload_json) THEN json_extract(payload_json, '$.limitRecovery.resetAt') END, CASE WHEN json_valid(payload_json) THEN json_extract(payload_json, '$.snoozedUntil') END) WHERE deleted_at IS NULL AND CASE WHEN json_valid(payload_json) THEN json_extract(payload_json, '$.limitRecovery.autoResume') END = 1;
CREATE INDEX orchestration_v2_projection_threads_pending_handoff_idx ON orchestration_v2_projection_threads(updated_at, thread_id) WHERE deleted_at IS NULL AND archived_at IS NULL AND (CASE WHEN json_valid(payload_json) THEN json_extract(payload_json, '$.handoff.state') END) IN ('pending', 'departing');
CREATE INDEX orchestration_v2_projection_threads_pull_requests_idx ON orchestration_v2_projection_threads(updated_at, thread_id, archived_at) WHERE deleted_at IS NULL AND (CASE WHEN json_valid(payload_json) THEN json_type(payload_json, '$.pullRequests[0]') END) IS NOT NULL;
CREATE INDEX orchestration_v2_projection_threads_root_thread_idx ON orchestration_v2_projection_threads(CASE WHEN json_valid(payload_json) THEN json_extract(payload_json, '$.lineage.rootThreadId') END);
CREATE INDEX orchestration_v2_projection_threads_subagent_result_idx ON orchestration_v2_projection_threads(thread_id, json_extract(payload_json, '$.lineage.parentThreadId')) WHERE CASE WHEN json_valid(payload_json) THEN json_extract(payload_json, '$.lineage.relationshipToParent') = 'subagent' AND json_extract(payload_json, '$.lineage.parentThreadId') IS NOT NULL AND json_extract(payload_json, '$.forkedFrom.type') = 'node' ELSE 0 END;
CREATE INDEX orchestration_v2_projection_threads_worktree_path_idx ON orchestration_v2_projection_threads(CASE WHEN json_valid(payload_json) THEN json_extract(payload_json, '$.worktreePath') END);
CREATE INDEX orchestration_v2_projection_threads_worktree_path_key_idx ON orchestration_v2_projection_threads(CASE WHEN json_valid(payload_json) THEN lower(rtrim(replace(trim(json_extract(payload_json, '$.worktreePath')), '\', '/'), '/')) END);
CREATE INDEX orchestration_v2_projection_requests_recovery_idx ON orchestration_v2_projection_runtime_requests(thread_id) WHERE status = 'pending';
CREATE INDEX orchestration_v2_projection_runtime_requests_thread_status_idx ON orchestration_v2_projection_runtime_requests(thread_id, status);
CREATE INDEX orchestration_v2_projection_context_transfers_fork_idx ON orchestration_v2_projection_context_transfers(target_thread_id) WHERE type = 'fork';
CREATE INDEX orchestration_v2_projection_context_transfers_target_thread_idx ON orchestration_v2_projection_context_transfers(target_thread_id, status);
CREATE INDEX orchestration_v2_projection_turn_items_active_ordinal_idx ON orchestration_v2_projection_turn_items(thread_id, ordinal, turn_item_id) WHERE status IN ('pending', 'running', 'waiting');
CREATE INDEX orchestration_v2_projection_turn_items_active_run_idx ON orchestration_v2_projection_turn_items(thread_id, run_id) WHERE status IN ('pending', 'running', 'waiting');
CREATE INDEX orchestration_v2_projection_turn_items_conversation_idx ON orchestration_v2_projection_turn_items(thread_id, ordinal, type, run_id) WHERE type NOT IN ('command_execution', 'reasoning', 'file_change', 'file_search', 'web_search', 'dynamic_tool');
CREATE INDEX orchestration_v2_projection_turn_items_message_ordinal_idx ON orchestration_v2_projection_turn_items(thread_id, json_extract(payload_json, '$.messageId'), ordinal) WHERE type IN ('user_message', 'assistant_message') AND json_valid(payload_json);
CREATE INDEX orchestration_v2_projection_turn_items_queued_input_idx ON orchestration_v2_projection_turn_items(run_id) WHERE type = 'user_message' AND json_valid(payload_json) AND json_extract(payload_json, '$.inputIntent') = 'queued_turn';
CREATE INDEX orchestration_v2_projection_turn_items_recovery_idx ON orchestration_v2_projection_turn_items(thread_id) WHERE type IN ('command_execution', 'dynamic_tool', 'subagent') AND status IN ('pending', 'running', 'waiting');
CREATE INDEX orchestration_v2_projection_turn_items_run_ordinal_idx ON orchestration_v2_projection_turn_items(run_id, ordinal);
CREATE INDEX orchestration_v2_projection_turn_items_shell_pending_idx ON orchestration_v2_projection_turn_items(thread_id, run_id) WHERE type IN ('command_execution', 'dynamic_tool', 'subagent') AND status NOT IN ('completed', 'interrupted', 'failed', 'cancelled');
CREATE INDEX orchestration_v2_projection_turn_items_stop_request_idx ON orchestration_v2_projection_turn_items(thread_id, run_id) WHERE type = 'run_interrupt_request';
CREATE INDEX orchestration_v2_projection_turn_items_thread_ordinal_idx ON orchestration_v2_projection_turn_items(thread_id, ordinal, turn_item_id);
CREATE INDEX orchestration_v2_projection_turn_items_thread_run_idx ON orchestration_v2_projection_turn_items(thread_id, run_id);
CREATE INDEX orchestration_v2_projection_turn_items_thread_type_idx ON orchestration_v2_projection_turn_items(thread_id, type, status);
CREATE INDEX orchestration_v2_projection_turn_items_usage_limit_idx ON orchestration_v2_projection_turn_items(thread_id) WHERE type = 'error' AND status = 'failed' AND CASE WHEN json_valid(payload_json) THEN json_extract(payload_json, '$.failure.class') = 'usage_limit' ELSE 0 END;
CREATE INDEX orchestration_v2_projection_turn_items_user_message_idx ON orchestration_v2_projection_turn_items(thread_id, ordinal, turn_item_id) WHERE type = 'user_message';
CREATE INDEX orchestration_v2_projection_turn_items_waiting_link_idx ON orchestration_v2_projection_turn_items(thread_id, updated_at DESC, turn_item_id DESC) WHERE type = 'link_request' AND status = 'waiting';

-- Scheduled-task storage predates c4ce7b0. The legacy shape stops at migration 146,
-- before migration 178 added created_from_json.
CREATE TABLE scheduled_tasks (
      task_id TEXT PRIMARY KEY,
      title TEXT NOT NULL,
      prompt TEXT NOT NULL,
      enabled INTEGER NOT NULL,
      schedule_json TEXT NOT NULL,
      project_id TEXT NOT NULL,
      thread_id TEXT,
      workspace_strategy_json TEXT NOT NULL,
      model_selection_json TEXT NOT NULL,
      runtime_mode TEXT NOT NULL,
      interaction_mode TEXT NOT NULL,
      created_by TEXT NOT NULL,
      creation_source TEXT NOT NULL,
      created_at TEXT NOT NULL,
      updated_at TEXT NOT NULL,
      next_run_at TEXT,
      last_run_at TEXT,
      last_run_status TEXT NOT NULL,
      last_run_error TEXT,
      run_count INTEGER NOT NULL,
      webhook_token TEXT,
      webhook_secret TEXT,
      last_run_webhook_delivery_id TEXT,
      thread_mode TEXT NOT NULL DEFAULT 'new_thread',
      pending_outcome_thread_id TEXT,
      pending_outcome_message_id TEXT,
      gate_script TEXT,
      send_mode TEXT NOT NULL DEFAULT 'queue',
      last_run_queued INTEGER NOT NULL DEFAULT 0
    );
CREATE INDEX idx_scheduled_tasks_due
    ON scheduled_tasks(enabled, next_run_at)
    WHERE enabled = 1 AND next_run_at IS NOT NULL;
CREATE INDEX idx_scheduled_tasks_project
    ON scheduled_tasks(project_id, updated_at);
