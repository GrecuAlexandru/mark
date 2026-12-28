//! Each adapter owns its provider tickets. Present all pending requests in
//! the existing UI, with a single actionable head across clients.
use super::*;
use std::sync::Mutex;

#[derive(Default)]
struct Source {
    actor: String,
    tickets: Vec<(String, String)>,
    front: Option<(String, String)>,
}

#[derive(Default)]
struct Queue {
    sources: VecDeque<Source>,
    visible: Option<String>,
}

pub(in crate::harness) struct Permissions<'a> {
    pub(super) emit: Sink<'a>,
    queue: Mutex<Queue>,
    enabled: bool,
}

impl<'a> Permissions<'a> {
    pub(in crate::harness) fn new(t: &Turn, emit: Sink<'a>) -> Self {
        Self {
            emit,
            queue: Mutex::default(),
            enabled: t
                .options
                .delegation
                .as_ref()
                .is_some_and(|access| access.grant.enabled()),
        }
    }

    pub(in crate::harness) fn root(&self, s: Signal) {
        self.route("", s);
    }

    pub(super) fn route(&self, actor: &str, s: Signal) {
        if !self.enabled
            || !matches!(
                s,
                Signal::Tickets(_) | Signal::Approval(..) | Signal::Withdrawn
            )
        {
            (self.emit)(s);
            return;
        }
        let mut queue = self.queue.lock().unwrap();
        let index = queue.sources.iter().position(|v| v.actor == actor);
        let source = if let Some(i) = index {
            &mut queue.sources[i]
        } else {
            queue.sources.push_back(Source {
                actor: actor.to_owned(),
                ..Default::default()
            });
            queue.sources.back_mut().unwrap()
        };
        match s {
            Signal::Tickets(list) => {
                if source.tickets.first() != list.first() {
                    source.front = None;
                }
                source.tickets = list;
            }
            Signal::Approval(id, question) => source.front = Some((id, question)),
            Signal::Withdrawn => source.front = None,
            _ => unreachable!(),
        }
        queue
            .sources
            .retain(|v| !v.tickets.is_empty() || v.front.is_some());
        let next = queue.sources.iter().find_map(|s| s.front.clone());
        let key = next.as_ref().map(|(key, _)| key.clone());
        let changed = key != queue.visible;
        if changed && queue.visible.is_some() {
            (self.emit)(Signal::Withdrawn);
        }
        queue.visible = key;
        (self.emit)(Signal::Tickets(
            queue
                .sources
                .iter()
                .flat_map(|s| s.tickets.iter().cloned())
                .collect(),
        ));
        if changed && let Some((id, question)) = next {
            (self.emit)(Signal::Approval(id, question));
        }
    }
}
