use super::*;
use std::pin::Pin;

impl Team<'_> {
    /// Only the root's current turn is allowed to create work. RPC ID zero
    /// is valid. The app-server call ID is the stable idempotency key.
    pub(in crate::harness) fn request(
        &mut self,
        parent: &Turn,
        owner: Option<&str>,
        callback: Callback<'_>,
    ) -> Result<Option<Value>> {
        let Callback {
            root,
            turn,
            rpc,
            params,
            completed,
        } = callback;
        ensure!(
            rpc.is_i64()
                || rpc
                    .as_str()
                    .is_some_and(|id| !id.is_empty() && id.len() <= 256),
            "Malformed Mark delegation RPC ID"
        );
        // An RPC ID may have only one outstanding reply, even for an
        // otherwise valid cache hit or an invalid request on another thread.
        if let Some(active) = self.active.values().find(|call| call.rpc == *rpc) {
            ensure!(
                self.calls[&blake3::hash(active.call_id.as_bytes())]
                    == blake3::hash(&serde_json::to_vec(params)?),
                "Conflicting delegation RPC identifier."
            );
            return Ok(None);
        }
        let failure =
            |reason: &str| Some(json!({"id":rpc,"result":output(json!({"error":reason}), false)}));
        let Some(call_id) = params["callId"].as_str().filter(|id| {
            !id.trim().is_empty() && id.len() <= 256 && !id.chars().any(char::is_control)
        }) else {
            return Ok(failure("Invalid delegation call ID."));
        };
        if turn.is_empty()
            || params["threadId"] != root
            || params["turnId"] != turn
            || !params["namespace"].is_null()
            || parent.options.delegate.is_some()
            || parent.options.read_only
        {
            return Ok(failure("Only the active Mark lead can delegate."));
        }
        let Some(access) = &parent.options.delegation else {
            return Ok(failure("Team delegation is unavailable for this action."));
        };
        if !access.grant.enabled() {
            return Ok(failure(
                "The owner did not enable Mark specialists for this message. Do not retry or use another client.",
            ));
        }
        let fingerprint = blake3::hash(&serde_json::to_vec(params)?);
        let key = blake3::hash(call_id.as_bytes());
        if let Some(prior) = self.calls.get(&key) {
            if *prior != fingerprint {
                return Ok(failure(
                    "Conflicting repeat delegation request. Nothing was sent.",
                ));
            }
            if let Some((_, result)) = self.replies.iter().find(|(id, _)| *id == key) {
                return Ok(Some(json!({"id":rpc,"result":result})));
            }
            return Ok(failure("This specialist request was already received."));
        }
        if completed {
            return Ok(failure(
                "This tool call has already ended. Nothing was sent.",
            ));
        }
        if let Some(expected) = &access.reviewer {
            self.owners[Provider::Claude.slot()].get_or_insert_with(|| expected.clone());
        }
        if let Some(account) = owner {
            self.owners[Provider::Codex.slot()] = Some(account.to_owned());
        }
        #[cfg(test)]
        let scripted = parent.options.scripted_codex && access.fixture.is_some();
        #[cfg(not(test))]
        let scripted = false;
        if owner.is_none() && !scripted {
            return Ok(failure(
                "A verified lead account is required to start a specialist.",
            ));
        }
        self.calls.insert(key, fingerprint);
        if let Err(e) = self.launch(parent, access, rpc, call_id, params) {
            let result = output(json!({"error":e.to_string()}), false);
            self.remember_reply(key, &result);
            return Ok(Some(json!({"id":rpc,"result":result})));
        }
        Ok(None)
    }

    fn launch(
        &mut self,
        parent: &Turn,
        access: &Access,
        rpc: &Value,
        call_id: &str,
        params: &Value,
    ) -> Result<()> {
        let arguments = &params["arguments"];
        ensure!(
            arguments.is_object(),
            "Expected an object with Mark delegation arguments."
        );
        let (role, follow_up, task, component, include_from) = match params["tool"].as_str() {
            Some("mark_delegate") => {
                let req: Delegate = serde_json::from_value(arguments.clone())
                    .context("Use mark_delegate with role testing or design_review and a task.")?;
                (req.role, None, req.task, req.component, req.include_from)
            }
            Some("mark_message") => {
                let req: Message = serde_json::from_value(arguments.clone())
                    .context("Use mark_message with an agent_id and a message.")?;
                let prior = self
                    .finished
                    .get(&req.agent_id)
                    .context("Unknown or unavailable Mark specialist. Use the latest successful agent_id for this role in this run.")?;
                (
                    prior.role,
                    Some(req.agent_id),
                    req.message,
                    req.component,
                    req.include_from,
                )
            }
            _ => bail!("Unknown Mark delegation tool."),
        };
        ensure!(
            access.grant.permits(role),
            "This specialist was not enabled by the owner."
        );
        ensure!(
            !task.trim().is_empty() && !task.contains('\0'),
            "Use a nonempty specialist brief without NUL characters."
        );
        ensure!(
            !self.blocked[role.provider().slot()],
            "This specialist stopped or delivery was uncertain. Do not retry during this run."
        );
        if role == Role::DesignReview && !self.rejected_reviews.is_empty() {
            ensure!(
                !self
                    .rejected_reviews
                    .contains(&review_key(component.as_deref(), &task)),
                "Claude already rejected this assignment. Nothing was resent. Continue independent work."
            );
        }
        ensure!(
            !self.active.values().any(|call| call.member.role == role),
            "This role has an assignment in progress. Wait for its result before following up."
        );
        let peer = if let Some(id) = &include_from {
            let member = self
                .finished
                .get(id)
                .or_else(|| {
                    self.active
                        .values()
                        .find(|call| !call.stopped && &call.member.id == id)
                        .map(|call| &call.member)
                })
                .filter(|m| !m.history.is_empty())
                .context("Unknown source specialist in this run.")?;
            ensure!(
                role != member.role && access.grant.permits(member.role),
                "Only a different authorized specialist may provide a peer report."
            );
            Some(member)
        } else {
            None
        };
        let views = if let Some(slug) = &component {
            ensure!(
                role == Role::DesignReview && access.grant.views() && crate::project::slug_ok(slug),
                "Use a catalog slug for owner-authorized design review captures only."
            );
            Some((
                access
                    .views
                    .clone()
                    .context("There is no trusted capture profile for this project.")?,
                slug.clone(),
            ))
        } else {
            None
        };
        // Wait only behind our own live specialist. Waiting for another
        // lead could deadlock an entire project with no spare workers.
        let (slot, queued, gate) = match access.slots.clone().try_acquire_owned() {
            Ok(slot) => (Some(slot), None, None),
            Err(_) if self.active.values().any(|c| c.slot.is_some()) => {
                let (ready, gate) = tokio::sync::oneshot::channel();
                (None, Some(ready), Some(gate))
            }
            Err(_) => bail!(
                "All local worker slots are occupied. Continue independent work. Do not poll."
            ),
        };
        let fresh = Member::new(role);
        let member = follow_up.as_ref().map_or(&fresh, |id| &self.finished[id]);
        let dispatch = Uuid::new_v4();
        // The lead can point to sent attachments but cannot authorize a draft.
        let files = parent
            .options
            .uploads
            .as_ref()
            .map(|scope| scope.published(&task))
            .transpose()?
            .unwrap_or_default();
        let mut turn = Turn {
            provider: role.provider(),
            cwd: parent.cwd.clone(),
            model: role.model(&parent.model).into(),
            effort: role.effort().into(),
            session: member.session.clone(),
            images: Vec::new(),
            prompt: member.prompt(&task, peer),
            options: TurnOptions {
                interactive: parent.options.interactive,
                delegate: Some(role),
                uploads: parent.options.uploads.clone(),
                files,
                checkout: parent.options.checkout,
                account: self.owners[role.provider().slot()].clone(),
                dispatch_id: Some(dispatch),
                ..Default::default()
            },
        };
        if !turn.options.files.is_empty() {
            turn.prompt.insert_str(0, crate::uploads::GUIDANCE);
        }
        validate(&turn)?;
        let state = match &member.store {
            Some(store) => Arc::clone(store),
            None => temporary_home(access)?,
        };
        let peer_label = peer.map(|peer| peer.role.label());
        let mut member = if let Some(id) = follow_up {
            self.finished
                .remove(&id)
                .context("Specialist no longer available.")?
        } else {
            fresh
        };
        if role == Role::Testing {
            member.store = Some(Arc::clone(&state));
        }
        let (controls, rx) = mpsc::unbounded_channel();
        let call = Call {
            rpc: rpc.clone(),
            call_id: call_id.to_owned(),
            dispatch,
            task,
            member,
            component: component.clone(),
            design: None,
            controls,
            clock: None,
            answer: None,
            account: None,
            approval: None,
            steerable: false,
            stopped: false,
            withdrawn: false,
            slot,
            queued,
        };
        let origin = if call.member.history.is_empty() {
            "Lead assignment"
        } else {
            "Lead follow-up"
        };
        let mut title = origin.to_owned();
        if let Some(peer) = peer_label {
            title.push_str(&format!(" · with {peer} report"));
        }
        if let Some(slug) = component {
            title.push_str(&format!(" · {slug} views"));
        }
        (self.hub.emit)(call.activity(
            "starting",
            if gate.is_some() {
                "Waiting for a team worker"
            } else {
                "Connecting"
            },
        ));
        (self.hub.emit)(Signal::Activity(Activity {
            actor: call.member.id.clone(),
            agent: role.label().into(),
            key: format!("team/{dispatch}/request"),
            kind: "system".into(),
            title,
            text: call.task.clone(),
            ..Default::default()
        }));
        self.active.insert(dispatch, call);
        self.tasks.spawn(
            Client {
                turn,
                store: state,
                gate,
                views,
                #[cfg(test)]
                fixture: access.fixture.clone(),
            }
            .start(dispatch, rx, self.tx.clone()),
        );
        Ok(())
    }
}

fn temporary_home(_access: &Access) -> Result<Arc<tempfile::TempDir>> {
    let mut builder = tempfile::Builder::new();
    builder
        .prefix("specialist-")
        .permissions(fs::Permissions::from_mode(0o700));
    #[cfg(test)]
    if _access.fixture.is_some() {
        return Ok(Arc::new(builder.tempdir()?));
    }
    Ok(Arc::new(builder.tempdir_in(storage_root()?)?))
}

struct Client {
    turn: Turn,
    store: Arc<tempfile::TempDir>,
    gate: Option<tokio::sync::oneshot::Receiver<()>>,
    views: Option<(Arc<Views>, String)>,
    #[cfg(test)]
    fixture: Option<PathBuf>,
}

impl Client {
    // The type boundary also keeps the lead's async state machine finite:
    // both levels use the very same harness, but only the lead has Access.
    fn start(
        self,
        dispatch: Uuid,
        rx: Controls,
        tx: UnboundedSender<(Uuid, Update)>,
    ) -> Pin<Box<dyn Future<Output = ()> + Send>> {
        Box::pin(async move {
            let pipe = tx.clone();
            let emit = move |s| {
                let _ = pipe.send((dispatch, Update::Event(Box::new(s))));
            };
            let result = self.run(emit, rx).await;
            let _ = tx.send((dispatch, Update::Done(result)));
        })
    }

    async fn run(
        mut self,
        emit: impl Fn(Signal) + Clone + Send + Sync + 'static,
        mut rx: Controls,
    ) -> Result<Delivery> {
        if let Some(gate) = self.gate.take() {
            tokio::select! {
                biased;
                _ = cancel_before_start(&mut rx, &emit) => bail!("Specialist stopped while queued."),
                result = gate => result.context("Team worker no longer available.")?,
            }
        }
        let comparison = if let Some((views, slug)) = self.views.take() {
            Some(
                views
                    .capture(&slug, &mut self.turn, &emit, &mut rx)
                    .await
                    .context("Could not verify the current component captures.")?,
            )
        } else {
            None
        };
        self.invoke(emit.clone(), rx).await?;
        if let Some(comparison) = comparison {
            match tokio::task::spawn_blocking(move || comparison.finish()).await? {
                Ok(Some(design)) => emit(Signal::Design(design)),
                Ok(None) => {}
                Err(error) => {
                    let reason = format!("{error:#}");
                    emit(Signal::Activity(Activity {
                        kind: "system".into(),
                        title: "Design alternative rejected".into(),
                        text: label(&reason),
                        status: "failed".into(),
                        ..Default::default()
                    }));
                    return Ok(Delivery::InvalidAlternative(rejection(&reason)));
                }
            }
        }
        Ok(Delivery::Completed)
    }

    async fn invoke(
        self,
        emit: impl Fn(Signal) + Send + Sync + 'static,
        rx: Controls,
    ) -> Result<()> {
        #[cfg(test)]
        if let Some(script) = self.fixture {
            let mut cmd = Command::new("/usr/bin/python3");
            cmd.env_clear()
                .env("PATH", "/usr/bin")
                .current_dir(&self.turn.cwd)
                .env(
                    "MARK_FIXTURE_ROLE",
                    match self.turn.options.delegate {
                        Some(Role::Testing) => "testing",
                        Some(Role::DesignReview) => "design_review",
                        None => bail!("Missing fixture role."),
                    },
                )
                .arg("-I")
                .arg(script);
            if let Some(output) = &self.turn.options.design_output {
                cmd.env("MARK_FIXTURE_DESIGN_OUTPUT", output.join("files"));
            }
            return crate::harness::fixture(cmd, self.turn, emit, rx).await;
        }
        run_in(self.turn, ClientHome::Specialist(&self.store), emit, rx).await
    }
}

// Keep checkout paths and local errors off the lead provider's wire.
fn rejection(reason: &str) -> &'static str {
    let lower = reason.to_ascii_lowercase();
    if lower.contains("changed") || lower.contains("checkout") {
        "No B was archived. The checkout could not be verified against A. Let edits finish, then request fresh views of the same component."
    } else if lower.contains("limit") || lower.contains("size") {
        "No B was archived. Reduce the proposed changes to essential UI source files before requesting a fresh comparison."
    } else {
        "Mark could not validate B. For a corrected comparison, request only complete UTF-8 replacements of existing UI source files in .mark-proposal. No new files, links, tests, configuration or notes."
    }
}
