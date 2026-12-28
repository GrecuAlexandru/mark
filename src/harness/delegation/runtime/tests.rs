use super::*;

fn lead() -> Turn {
    Turn {
        provider: Provider::Codex,
        cwd: "/tmp".into(),
        prompt: "Check the dialog".into(),
        session: None,
        model: "gpt-6.3-astra".into(),
        effort: "high".into(),
        images: vec![],
        options: TurnOptions {
            delegation: Some(Access::fixture("/unused".into())),
            dispatch_id: Some(Uuid::new_v4()),
            ..Default::default()
        },
    }
}

fn request(id: &str, role: Role) -> Value {
    json!({"threadId":"lead","turnId":"t","tool":"mark_delegate","callId":id,
        "arguments":{"role":role,"task":"Check the dialog"}})
}

fn callback<'a>(rpc: &'a Value, params: &'a Value) -> Callback<'a> {
    Callback {
        root: "lead",
        turn: "t",
        rpc,
        params,
        completed: false,
    }
}

#[test]
fn only_leading_owner_directives_authorize_specialists_and_screenshots() {
    for text in [
        "Review using Opus",
        "Do this\n/team /views",
        "/teams Test",
        "‘@opus’",
        "@opus5.6",
        "/goal Make a /team",
    ] {
        assert!(!instruction(text).grant.enabled(), "{text}");
    }
    let test = instruction("  @astra-medium /views Verify");
    assert!(test.grant.testing && !test.grant.views() && !test.grant.review);
    let design = instruction("/goal @opus /views  Check the mobile trigger");
    assert!(design.goal && design.grant.views() && !design.grant.testing);
    assert_eq!(design.text, "Check the mobile trigger");
}

#[test]
fn malformed_and_foreign_requests_cannot_start_a_client() -> Result<()> {
    let parent = lead();
    let hub = Permissions::new(&parent, &|_| panic!("No client should start"));
    let mut team = Team::new(&hub);
    let zero = json!(0);
    let valid = request("first", Role::Testing);
    assert!(
        team.request(&parent, None, callback(&zero, &valid))?
            .is_some()
    );
    assert!(
        team.request(&parent, Some("A"), callback(&Value::Null, &valid))
            .is_err()
    );
    let mut attempt = 0;
    for (field, value) in [
        ("threadId", json!("sibling")),
        ("turnId", json!("old")),
        ("namespace", json!("another-server")),
        ("tool", json!("run_shell")),
        (
            "arguments",
            json!({"role":"testing","task":"Check","model":"untrusted"}),
        ),
        (
            "arguments",
            json!({"role":"design_review","task":"Check","component":"../secret"}),
        ),
        (
            "arguments",
            json!({"role":"testing","task":"Check","component":"dialog"}),
        ),
        ("arguments", json!({"role":"other","task":"Check"})),
        ("arguments", json!({"role":"testing","task":" "})),
        (
            "arguments",
            json!({"role":"design_review","task":"bad\0brief"}),
        ),
        (
            "arguments",
            json!({"role":"testing","task":"Check","include_from":"unrelated"}),
        ),
    ] {
        attempt += 1;
        let mut bad = valid.clone();
        bad["callId"] = json!(format!("malformed-{attempt}"));
        bad[field] = value;
        let result = team
            .request(&parent, Some("A"), callback(&zero, &bad))?
            .unwrap();
        assert_eq!(result["result"]["success"], false);
    }
    assert!(!team.busy());
    Ok(())
}

#[test]
fn design_followup_preserves_complete_text_for_the_three_most_recent_exchanges() -> Result<()> {
    let mut reviewer = Member::new(Role::DesignReview);
    let exchange = |index| {
        (
            format!("Question {index} {} done", "🔎\n".repeat(12_000)),
            format!("Answer {index} {} done", "\"✓\"".repeat(8_000)),
        )
    };
    for i in 1..=4 {
        let (question, answer) = exchange(i);
        reviewer.remember(question, answer);
    }
    let prompt = reviewer.prompt("Check again", None);
    let encoded = prompt.lines().find(|line| line.starts_with("[[")).unwrap();
    let recent: Vec<(String, String)> = serde_json::from_str(encoded)?;
    assert_eq!(recent, [exchange(2), exchange(3), exchange(4)]);
    Ok(())
}

#[tokio::test]
async fn uncertain_design_delivery_cannot_be_retried_with_a_new_call_id() -> Result<()> {
    let parent = lead();
    let hub = Permissions::new(&parent, &|_| {});
    let mut team = Team::new(&hub);
    let first = request("first", Role::DesignReview);
    assert!(
        team.request(&parent, Some("A"), callback(&json!(1), &first))?
            .is_none()
    );
    team.tasks.shutdown().await;
    let call = team.active.values_mut().next().unwrap();
    let dispatch = call.dispatch;
    call.account = Some("verified".into());
    let (receipt, _) = tokio::sync::oneshot::channel();
    call.signal(Signal::BeforeSend(receipt), &hub)?;
    let Change::Report(reply) = team.finish(
        dispatch,
        Err(anyhow::anyhow!("Provider exited before completion")),
    )?
    else {
        panic!("Missing delivery diagnostic");
    };
    assert!(reply.to_string().contains("Delivery may have occurred"));
    let next = request("second", Role::DesignReview);
    let refused = team
        .request(&parent, Some("A"), callback(&json!(2), &next))?
        .unwrap();
    assert!(refused.to_string().contains("delivery was uncertain"));
    assert!(!team.busy());
    Ok(())
}

#[tokio::test]
async fn comparison_requires_archived_files_and_an_uncancelled_answer() -> Result<()> {
    let parent = lead();
    let emit = |signal| assert!(!matches!(signal, Signal::Design(_)));
    let hub = Permissions::new(&parent, &emit);
    let mut team = Team::new(&hub);
    for i in 0..3 {
        let rpc = json!(i);
        let params = request(&format!("review-{i}"), Role::DesignReview);
        assert!(
            team.request(&parent, Some("A"), callback(&rpc, &params))?
                .is_none()
        );
        team.tasks.shutdown().await;
        let call = team.active.values_mut().next().unwrap();
        let dispatch = call.dispatch;
        call.component = Some("toggle".into());
        call.answer = Some("I wrote a B.".into());
        if i < 2 {
            let (delivery, expected) = if i == 0 {
                (Delivery::Completed, "no_alternative")
            } else {
                (
                    Delivery::InvalidAlternative("Use existing files."),
                    "invalid_alternative",
                )
            };
            let Change::Report(reply) = team.finish(dispatch, Ok(delivery))? else {
                panic!("Missing specialist report")
            };
            let body: Value =
                serde_json::from_str(reply["result"]["contentItems"][0]["text"].as_str().unwrap())?;
            assert_eq!(body["answer"], "I wrote a B.");
            assert_eq!(body["comparison"]["status"], expected);
            assert_eq!(body["comparison"]["component"], "toggle");
            continue;
        }
        let dir = tempfile::tempdir()?;
        let repo = dir.path().join("repo");
        std::fs::create_dir(&repo)?;
        crate::tests::init(&repo)?;
        let base = crate::revision::Store::new(dir.path(), &repo)?.capture()?;
        let design = crate::design::Design::new(
            "toggle".into(),
            base,
            "b".repeat(64),
            vec!["toggle.html".into()],
        );
        call.signal(Signal::Design(Box::new(design)), &hub)?;
        team.withdraw(&rpc, true);
        assert!(matches!(
            team.finish(dispatch, Ok(Delivery::Completed))?,
            Change::Continue
        ));
    }
    Ok(())
}

#[tokio::test]
async fn long_dispatch_releases_old_homes_and_never_redispatches_replays() -> Result<()> {
    let parent = lead();
    let hub = Permissions::new(&parent, &|_| {});
    let mut team = Team::new(&hub);
    let mut previous: Option<PathBuf> = None;
    for i in 0..100 {
        let params = request(&format!("call-{i}"), Role::Testing);
        let rpc = json!(i);
        assert!(
            team.request(&parent, Some("A"), callback(&rpc, &params))?
                .is_none()
        );
        // Abort before this single-threaded executor polls the client. Drive
        // completion directly so this test never starts a provider process.
        team.tasks.shutdown().await;
        let call = team.active.values_mut().next().unwrap();
        let dispatch = call.dispatch;
        let path = call.member.store.as_ref().unwrap().path().to_owned();
        call.answer = Some(format!("Verified assignment {i}"));
        let Change::Report(report) = team.finish(dispatch, Ok(Delivery::Completed))? else {
            panic!("Expected a specialist report for assignment {i}");
        };
        assert_eq!(report["result"]["success"], true);
        if let Some(old) = previous.replace(path) {
            assert!(!old.exists());
        }
        assert_eq!(team.finished.len(), 1);
        assert!(team.replies.len() <= RECENT_REPLIES);
        let retry = json!(100 + i);
        let replay = team
            .request(&parent, Some("A"), callback(&retry, &params))?
            .unwrap();
        assert_eq!(replay["id"], retry);
        assert_eq!(replay["result"], report["result"]);
        assert!(!team.busy());
    }
    assert_eq!(team.calls.len(), 100);
    // Expired results and conflicting retries still have receipts.
    for role in [Role::Testing, Role::DesignReview] {
        let replay = team
            .request(
                &parent,
                Some("A"),
                callback(&json!(201), &request("call-0", role)),
            )?
            .unwrap();
        assert_eq!(replay["result"]["success"], false);
        assert!(!team.busy());
    }
    let member = team.finished.values().next().unwrap();
    let follow_up = json!({"threadId":"lead","turnId":"t","tool":"mark_message","callId":"follow-up",
        "arguments":{"agent_id":member.id,"message":"Verify again"}});
    assert!(
        team.request(&parent, Some("A"), callback(&json!(202), &follow_up))?
            .is_none()
    );
    team.tasks.shutdown().await;
    let call = team.active.values().next().unwrap();
    let path = previous.unwrap();
    assert_eq!(call.member.store.as_ref().unwrap().path(), path);
    let dispatch = call.dispatch;
    team.withdraw(&json!(202), true);
    assert!(matches!(
        team.finish(dispatch, Ok(Delivery::Completed))?,
        Change::Continue
    ));
    assert!(!path.exists());
    assert!(!team.busy());
    Ok(())
}

#[tokio::test]
async fn withdrawn_call_and_stale_stop_do_not_reuse_storage_or_the_live_rpc() -> Result<()> {
    let parent = lead();
    let hub = Permissions::new(&parent, &|_| {});
    let mut team = Team::new(&hub);
    let rpc = json!(0);
    let first = request("a", Role::Testing);
    // This single-threaded executor won't poll either client before abort.
    assert!(
        team.request(&parent, Some("A"), callback(&rpc, &first))?
            .is_none()
    );
    assert!(
        team.request(&parent, Some("A"), callback(&rpc, &first))?
            .is_none()
    );
    assert!(
        team.request(
            &parent,
            Some("A"),
            callback(&rpc, &request("b", Role::DesignReview))
        )
        .is_err()
    );
    assert_eq!(team.active.len(), 1);
    let call = team.active.values().next().unwrap();
    let (dispatch, id) = (call.dispatch, call.member.id.clone());
    let path = call.member.store.as_ref().unwrap().path().to_owned();
    assert_eq!(path.metadata()?.permissions().mode() & 0o777, 0o700);
    assert!(team.control(&id, "wrong-turn", None));
    assert!(!team.active[&dispatch].stopped);
    team.withdraw(&rpc, true);
    assert!(team.active[&dispatch].withdrawn && team.active[&dispatch].stopped);
    team.tasks.shutdown().await;
    assert!(matches!(
        team.finish(dispatch, Ok(Delivery::Completed))?,
        Change::Continue
    ));
    assert!(!path.exists() && !team.busy());
    assert_eq!(
        parent
            .options
            .delegation
            .as_ref()
            .unwrap()
            .slots
            .available_permits(),
        2
    );
    let again = request("new", Role::Testing);
    assert!(
        team.request(&parent, Some("A"), callback(&rpc, &again))?
            .is_some()
    );
    assert!(!team.busy());
    Ok(())
}

#[test]
fn a_provisional_cache_read_cannot_cancel_another_clients_spend() {
    let testing = Usage {
        total: Some(85),
        input: Some(70),
        cached_input: Some(20),
        ..Default::default()
    };
    let partial = Usage {
        cached_input: Some(9000),
        output: Some(7),
        ..Default::default()
    };
    let complete = Usage {
        input: Some(9150),
        total: Some(9157),
        ..partial.clone()
    };
    assert_eq!(uncached(&testing) + uncached(&partial), 72);
    assert_eq!(uncached(&testing) + uncached(&complete), 222);
}
