use super::*;
use rusqlite::params;

const LEGACY: &str = include_str!("../../../../test/fixtures/t3-schema-c4ce7b0.sql");

impl Fixture {
    fn migrate(&mut self, id: i64, seconds: i64) -> &mut Self {
        let name = match id {
            146 => "EffectOutboxPruneIndex",
            178 => "ScheduledTaskCreatedFrom",
            190 => "LaunchNotices",
            191 => "SubagentThreadIndex",
            _ => "Future",
        };
        self.db
            .execute(
                "INSERT INTO effect_sql_migrations VALUES(?1,datetime(?2),?3)",
                params![id, iso(seconds), name],
            )
            .unwrap();
        self
    }

    fn task(&mut self, id: &str, next: Option<i64>, kind: &str) -> &mut Self {
        self.scheduled = true;
        self.db.execute("INSERT INTO scheduled_tasks(task_id,title,prompt,enabled,schedule_json,project_id,thread_id,
            workspace_strategy_json,model_selection_json,runtime_mode,interaction_mode,created_by,
            creation_source,created_at,updated_at,next_run_at,last_run_status,run_count,thread_mode,webhook_secret)
            VALUES(?1,'PRIVATE_TITLE','PRIVATE_PROMPT',1,?2,'project','th','{}','{}','','','','',?3,?4,?5,'succeeded',1,'continue','PRIVATE_SECRET')",
            params![id,json!({"type":kind,"description":"PRIVATE_DESCRIPTION"}).to_string(),iso(-1),iso(4),next.map(iso)]).unwrap();
        self
    }
}

fn step() -> Value {
    thread(json!({"lineage":{"workflowStep":true}}))
}

#[test]
fn a_marker_is_a_lower_bound_per_arm_not_a_database_version() {
    // Neither the migrated schema, a full day of newer events, nor a client
    // timestamp after migration can put an old completion on the new server.
    for seconds in [3, 6, 10, 100_000] {
        let mut f = Fixture::new();
        f.migrate(191, seconds)
            .event(5, "thread.metadata-updated", step())
            .complete()
            .event(110_000, "thread.visited", step());
        let g = &f.guards(&[("turn1", "run1")], 120_000)["turn1"];
        assert_eq!(g, &expect(&[(10, Err(DRIFTED))], &[(10, Err(DRIFTED))]));
    }
    let mut f = Fixture::new();
    f.migrate(190, 10)
        .event(5, "thread.metadata-updated", step())
        .complete()
        .event(
            110_000,
            "run.updated",
            run(
                "run2",
                2,
                json!({
                    "startedAt":iso(109_999),"completedAt":iso(110_000),"status":"completed"
                }),
            ),
        );
    let guards = f.guards(&[("turn1", "run1"), ("turn2", "run2")], 120_000);
    assert_eq!(guards["turn1"].arms[0].1, Err(DRIFTED));
    assert_eq!(guards["turn2"].arms[0].1, Ok(false));
    // Same-second fractions are not evidence. A later second is.
    let tx = f.db.transaction().unwrap();
    let marks = Markers::read(&tx).unwrap();
    assert_eq!(marks.at(at(10) + 999, Some(at(10) + 1)), Revision::Legacy);
    assert_eq!(marks.at(at(11), Some(at(11))), Revision::Reuse);
}

#[test]
fn unsupported_or_missing_markers_never_prove_a_predicate() {
    for sql in [
        "DROP TABLE effect_sql_migrations",
        "UPDATE effect_sql_migrations SET name='unexpected'",
        "UPDATE effect_sql_migrations SET created_at='not a date'",
        "INSERT INTO effect_sql_migrations VALUES(178,'2026-11-01 00:01:30','ScheduledTaskCreatedFrom')",
    ] {
        let mut f = Fixture::new();
        f.migrate(191, 0).db.execute_batch(sql).unwrap();
        f.event(5, "thread.metadata-updated", step()).complete();
        assert_eq!(f.run1().arms[0].1, Err(DRIFTED), "{sql}");
    }
    let mut f = Fixture::schema(LEGACY);
    f.event(5, "thread.metadata-updated", step()).complete();
    assert_eq!(f.run1().arms[0].1, Err(DRIFTED));
    f.migrate(146, 0);
    assert_eq!(f.run1().arms[0].1, Ok(false));
    let mut f = Fixture::new();
    f.migrate(191, 0)
        .migrate(192, 1)
        .complete()
        .event(20, "thread.metadata-updated", step())
        .event(30, "thread.future", json!({}));
    assert_eq!(
        f.run1().spans,
        vec![
            (at(10), Ok(true)),
            (at(20), Ok(false)),
            (at(30), Err(UNSUPPORTED))
        ]
    );
}

#[test]
fn codex_held_completion_cannot_upgrade_a_retargeted_timer() {
    let mut f = Fixture::new();
    f.migrate(191,0).complete()
        .event(11,"provider-thread.updated",provider_thread(json!({"id":"other","appThreadId":"child","driver":"codex"})))
        .event(15,"thread.metadata-updated",step())
        .event(20,"run.updated",run("old",0,json!({"providerThreadId":"other","status":"completed","startedAt":iso(6),"completedAt":iso(20)})));
    assert_eq!(
        f.run1().arms,
        vec![(at(10), Ok(true)), (at(20), Err(DRIFTED))]
    );
}

#[test]
fn each_known_ancestor_resolves_only_its_own_changes() {
    for (id, model, native) in [
        (146, Err(DRIFTED), Err(DRIFTED)),
        (178, Ok(false), Err(DRIFTED)),
        (190, Ok(false), Ok(true)),
        (191, Ok(false), Ok(true)),
    ] {
        let mut f = Fixture::new();
        f.migrate(id,0).complete()
            .event(20,"thread.model-selection-updated",thread(json!({"modelSelection":{"model":"another"}})))
            .event(30,"thread.model-selection-updated",thread(json!({})))
            .event(35,"turn-item.updated",item("child","subagent","running",json!({"origin":"app_owned"})))
            .event(40,"turn-item.updated",item("command","command_execution","running",json!({"input":"PRIVATE_COMMAND"})))
            .event(50,"provider-thread.updated",provider_thread(json!({"pendingBackgroundTasks":[{"kind":"monitor","taskId":"PRIVATE_TASK"}]})))
            .event(60,"provider-thread.updated",provider_thread(json!({"pendingBackgroundTasks":[{"kind":"command","taskId":"claude-session-cron:PRIVATE"}]})))
            .event(70,"provider-thread.updated",provider_thread(json!({})))
            .event(80,"run.background-work-cancelled",json!({"runId":"run1","restartCancelledBackgroundWork":[{"kind":"shell","awaited":true,"label":"PRIVATE"}]}));
        let g = f.run1();
        let guard = |t| {
            g.spans
                .iter()
                .rev()
                .find(|(from, _)| *from <= at(t))
                .unwrap()
                .1
        };
        assert_eq!(guard(20), model);
        assert_eq!(guard(35), Ok(true));
        assert_eq!(guard(40), native);
        assert_eq!(guard(50), native);
        assert_eq!(guard(60), Ok(false));
        assert_eq!(guard(70), native);
        assert_eq!(guard(80), if id >= 190 { Ok(false) } else { Err(DRIFTED) });
    }
}

#[test]
fn a_retained_cancellation_dates_the_loss_even_when_the_projection_includes_it() {
    let mut f = Fixture::new();
    f.migrate(190, 0).complete();
    let work = json!([{"kind":"shell","awaited":true,"label":"PRIVATE"}]);
    let row = run(
        "run1",
        1,
        json!({"status":"completed","startedAt":iso(3),
        "completedAt":iso(10),"restartCancelledBackgroundWork":work}),
    );
    f.db.execute(
        "INSERT INTO orchestration_v2_projection_runs VALUES('run1','th',1,'completed',?1)",
        [row.to_string()],
    )
    .unwrap();
    assert!(
        f.run1().arms[0]
            .1
            .unwrap_err()
            .contains("cancellation time")
    );
    f.event(
        600,
        "run.background-work-cancelled",
        json!({"runId":"run1","restartCancelledBackgroundWork":work}),
    );
    assert_eq!(
        f.run1(),
        expect(&[(10, Ok(true))], &[(10, Ok(true)), (600, Ok(false))])
    );
}

#[test]
fn scheduled_arms_preserve_own_and_competing_deadlines_across_revisions() {
    for (migration, possible, certain) in [
        (0, 600, None),
        (146, 600, Some(300)),
        (178, 600, Some(300)),
        (190, 300, Some(300)),
        (191, 300, Some(300)),
    ] {
        let mut f = if migration <= 146 {
            Fixture::schema(LEGACY)
        } else {
            Fixture::new()
        };
        if migration > 0 {
            f.migrate(migration, 0);
        }
        f.task("sender", Some(600), "cron")
            .task("peer", Some(300), "cron")
            .task("disabled", Some(30), "cron")
            .task("elsewhere", Some(40), "cron")
            .task("fresh", Some(50), "cron")
            .complete();
        f.db.execute_batch(
            "UPDATE scheduled_tasks SET enabled=0 WHERE task_id='disabled';
            UPDATE scheduled_tasks SET thread_id='other' WHERE task_id='elsewhere';
            UPDATE scheduled_tasks SET thread_mode='fresh_session' WHERE task_id='fresh'",
        )
        .unwrap();
        assert_eq!(
            f.run1().scheduled,
            vec![(
                at(10),
                Ok(T3Schedule {
                    possible_before: at(possible),
                    certain_before: certain.map(at)
                })
            )]
        );
    }
}

#[test]
fn only_a_settled_continuation_can_send_immediately() {
    let mut f = Fixture::new();
    f.migrate(191, 0).task("sender", None, "once").complete();
    assert!(f.run1().scheduled.is_empty());
    f.task("peer", Some(400), "cron");
    assert_eq!(
        f.run1().scheduled[0].1.unwrap().certain_before,
        Some(at(400))
    );
    for sql in [
        "UPDATE scheduled_tasks SET schedule_json=json_object('type','webhook') WHERE task_id='sender'",
        "UPDATE scheduled_tasks SET enabled=0 WHERE task_id='sender'",
    ] {
        f.db.execute_batch(sql).unwrap();
        assert!(f.run1().scheduled.is_empty());
    }
    let mut f = Fixture::new();
    f.migrate(191, 0)
        .task("sender", Some(400), "cron")
        .event(
            7,
            "turn-item.updated",
            item(
                "i",
                "subagent",
                "running",
                json!({"origin":"provider_native"}),
            ),
        )
        .complete();
    let g = f.run1();
    assert_eq!(g.arms[0].1, Ok(true));
    assert!(g.scheduled.is_empty());
    f.event(11,"turn-item.updated",item("i","subagent","completed",json!({})))
        .event(12,"run.updated",run("run1",1,json!({"status":"completed","startedAt":iso(3),"completedAt":iso(10),"checkpointId":"checkpoint"})));
    let g = f.run1();
    assert_eq!(g.checkpoint_at, Some(at(12)));
    assert_eq!(g.scheduled[0].0, at(12));
}

#[test]
fn a_changed_running_or_missing_task_is_not_evidence_of_idle() {
    for sql in [
        "DROP TABLE scheduled_tasks",
        "DELETE FROM scheduled_tasks WHERE task_id='sender'",
        "UPDATE scheduled_tasks SET updated_at='2026-12-31T00:00:00Z' WHERE task_id='peer'",
        "UPDATE scheduled_tasks SET last_run_status='running' WHERE task_id='sender'",
        "UPDATE scheduled_tasks SET next_run_at='broken' WHERE task_id='sender'",
    ] {
        let mut f = Fixture::new();
        f.migrate(191, 0)
            .task("sender", Some(500), "cron")
            .task("peer", Some(600), "cron")
            .complete();
        f.db.execute_batch(sql).unwrap();
        assert!(f.run1().scheduled[0].1.is_err(), "{sql}");
    }
    let mut f = Fixture::new();
    f.migrate(191, 0).task("sender", Some(500), "cron");
    f.event(10,"run.updated",run("run1",1,json!({"status":"completed","startedAt":iso(3),"completedAt":iso(10),"freshContext":true})));
    assert!(f.run1().scheduled.is_empty());
}

#[test]
fn interrupted_and_retried_commands_leave_evidence_without_arming_another_timer() {
    let mut f = Fixture::new();
    for (run_id, ordinal) in [("idle", 2), ("retry", 3)] {
        f.db.execute(
            "INSERT INTO orchestration_v2_projection_runs VALUES(?1,'th',?2,'completed',?3)",
            params![run_id, ordinal, json!({"userMessageId":run_id}).to_string()],
        )
        .unwrap();
        f.db.execute(
            "INSERT INTO orchestration_v2_projection_messages VALUES(?1,'th',?2)",
            params![
                run_id,
                json!({"role":"user","text":"\n/COMPACT\t","idleCompaction":"beforeCacheExpires"})
                    .to_string()
            ],
        )
        .unwrap();
    }
    f.migrate(191, 0).complete().event(
        200,
        "run.updated",
        run(
            "idle",
            2,
            json!({"status":"interrupted","startedAt":iso(180)}),
        ),
    );
    let first = f.run1().interrupted.unwrap();
    assert_eq!(
        first,
        T3Interruption {
            at: at(200),
            mode: T3IdleMode::BeforeCacheExpires,
            queued: Ok(false),
            checks_retry: true,
            retried: false
        }
    );
    f.event(220,"run.updated",run("retry",3,json!({"restartContinuationOfRunId":"idle","status":"completed","startedAt":iso(210),"completedAt":iso(220)})));
    let g = f.run1();
    assert!(g.interrupted.unwrap().retried);
    assert_eq!(g.arms, vec![(at(10), Ok(true))]);
}
