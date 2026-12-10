//! The single session owner. Event polling stays separate from state transitions.
use super::{
    CloseOutcome, Command, Dial, Phase, Socket, View, liveness, mouse_control, output, transport,
};
use crate::{
    login::{self, Credentials, Prompt},
    navigation::{self, Context, Intent, Stamp},
    navigation_job::{self, Destination, Flow, Progress as NavigationProgress},
    screen::Screen,
    telnet,
};
use std::{
    future::pending,
    time::{Duration, Instant},
};
use tokio::{
    sync::{mpsc, watch},
    time::{MissedTickBehavior, interval, timeout},
};
use tokio_tungstenite::tungstenite::{Error as SocketError, Message};

enum PendingInput {
    Adjacent {
        revision: u64,
        deadline: Instant,
        epoch: u64,
        down: bool,
    },
    Mouse {
        revision: u64,
        deadline: Instant,
    },
    Manual {
        revision: u64,
        deadline: Instant,
        streaming: bool,
        list_refresh: Option<ListRefresh>,
    },
    Refresh {
        revision: u64,
        deadline: Instant,
    },
}

struct ListRefresh {
    stamp: Stamp,
    due: Instant,
}
impl PendingInput {
    fn revision(&self) -> u64 {
        match self {
            Self::Adjacent { revision, .. }
            | Self::Manual { revision, .. }
            | Self::Refresh { revision, .. }
            | Self::Mouse { revision, .. } => *revision,
        }
    }
    fn expired(&self, now: Instant) -> bool {
        match self {
            Self::Adjacent { deadline, .. }
            | Self::Manual { deadline, .. }
            | Self::Refresh { deadline, .. }
            | Self::Mouse { deadline, .. } => now >= *deadline,
        }
    }
}

struct LoginAttempt {
    credentials: Credentials,
    deadline: Instant,
}

struct NavigationJob {
    flow: Flow,
    operation: Stamp,
    sequence: u64,
    serial: u64,
    epoch: u64,
}
enum EditorFlow {
    Color(crate::editor_color::Flow),
    Source(crate::editor_source::Flow),
}
enum EditorAction {
    Send(Vec<u8>),
    Wait,
    Done(Option<crate::editor_source::Snapshot>),
}
impl EditorFlow {
    fn stopped(&self) -> String {
        match self {
            Self::Color(_) => crate::msg!("editor-color-stopped"),
            Self::Source(_) => crate::msg!("draft-transfer-cancelled"),
        }
    }
    fn failure(&self, error: String) -> String {
        if !self.changed() {
            return error;
        }
        match self {
            Self::Color(_) => crate::msg!("editor-color-partial", error = error),
            Self::Source(_) => crate::msg!("draft-transfer-partial", error = error),
        }
    }
    fn changed(&self) -> bool {
        match self {
            Self::Color(f) => f.changed(),
            Self::Source(f) => f.changed(),
        }
    }
    fn next(&mut self, frame: &crate::screen::Frame) -> Result<EditorAction, String> {
        match self {
            Self::Color(f) => match f.next(frame)? {
                crate::editor_color::Action::Send(b) => Ok(EditorAction::Send(b)),
                crate::editor_color::Action::Wait => Ok(EditorAction::Wait),
                crate::editor_color::Action::Done(r) => r.map(|()| EditorAction::Done(None)),
            },
            Self::Source(f) => match f.next(frame)? {
                crate::editor_source::Action::Send(b) => Ok(EditorAction::Send(b)),
                crate::editor_source::Action::Wait => Ok(EditorAction::Wait),
                crate::editor_source::Action::Done(s) => Ok(EditorAction::Done(Some(s))),
            },
        }
    }
}
struct EditorJob {
    flow: EditorFlow,
    reply: tokio::sync::oneshot::Sender<Result<(), String>>,
    deadline: Instant,
    step_deadline: Instant,
    quiet_until: Instant,
    steps: usize,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum InputEffect {
    Command,
    PointerMotion,
}

struct DraftPost {
    stamp: Stamp,
    scope: crate::drafts::Scope,
    expires: Instant,
}
struct Session {
    draft_post: Option<DraftPost>,
    account_identity: login::AccountIdentity,
    mouse: crate::mouse::input::State,
    screen: Screen,
    endpoint: String,
    socket: Option<Socket>,
    dialing: Option<Dial>,
    framing: telnet::Framing,
    view: View,
    updates: watch::Sender<View>,
    dirty: bool,
    pending_input: Option<PendingInput>,
    login_attempt: Option<LoginAttempt>,
    login_followup: Option<login::FollowUp>,
    navigation_job: Option<NavigationJob>,
    editor_job: Option<EditorJob>,
    navigation_serial: u64,
    navigation_cancelled: Option<(Stamp, u64)>,
    visits: crate::recent_boards::Visits,
    visit_serial: u64,
    last_close: CloseOutcome,
    idle: liveness::Idle,
    keep_alive_interruptions: u64,
    timing: liveness::Timing,
    output: output::Deadline,
    reading_trail: crate::reading_notice::Trail,
}

pub(super) async fn run(
    screen: Screen,
    endpoint: String,
    mut commands: mpsc::Receiver<Command>,
    updates: watch::Sender<View>,
    timing: liveness::Timing,
    mut gates: watch::Receiver<super::SessionControls>,
    mut mouse_gates: watch::Receiver<mouse_control::Controls>,
) {
    let mut session = Session::new(screen, endpoint, updates, timing);
    let mut clock = interval(Duration::from_millis(16));
    let mut idle_clock = interval(timing.poll);
    idle_clock.set_missed_tick_behavior(MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            command = commands.recv() => {
                if matches!(mouse_gates.has_changed(),Ok(true)) {session.mouse_controls(*mouse_gates.borrow_and_update());}
                if matches!(gates.has_changed(),Ok(true)){session.ui_controls(*gates.borrow_and_update());}
                if session.command(command).await { break; }
            }
            changed=mouse_gates.changed()=>{
                if changed.is_err() {session.stop().await;break;}
                session.mouse_controls(*mouse_gates.borrow_and_update());
            }
            changed = gates.changed() => {
                if changed.is_err() { session.stop().await; break; }
                session.ui_controls(*gates.borrow_and_update());
            }
            result = async {
                match session.dialing.as_mut() { Some(task) => task.await, None => pending().await }
            } => session.connected(result),
            incoming = async {
                match session.socket.as_mut() { Some(socket) => socket.next().await, None => pending().await }
            } => session.receive(incoming).await,
            _ = clock.tick(), if session.dirty || session.output.active() || session.navigation_job.is_some() || session.editor_job.is_some() || session.has_list_refresh() || matches!(session.pending_input, Some(PendingInput::Adjacent { .. })) => {
                if session.output.expire(Instant::now()) {
                    session.screen.release_synchronized_output();
                    session.continue_login().await;
                    session.dirty = true;
                }
                if let Some(message) = session.navigation_job.as_ref().filter(|job|job.flow.expired(Instant::now())).map(|job|job.flow.timeout_message()) {
                    session.stop_navigation(message);
                }
                // Automatic steps yield to already queued manual input/UI state.
                if commands.is_empty() && matches!(gates.has_changed(),Ok(false)) {
                    session.advance_navigation(Instant::now()).await;
                    session.advance_editor(Instant::now()).await;
                    session.advance_adjacent(Instant::now()).await;
                    session.refresh_unanswered_list_move(Instant::now()).await;
                }
                if session.dirty { session.publish(); }
            },
            _ = idle_clock.tick() => {
                let now = Instant::now();
                session.idle.tick(now);
                session.expire_login(now);
                // Automatic work yields to queued input/UI state, without a biased select.
                if !commands.is_empty() || !matches!(gates.has_changed(), Ok(false)) { continue; }
                session.refresh(now).await;
            }
        }
        // A response wait cannot outlive its connection or replace its close reason.
        if session.view.phase != Phase::Connected {
            session.stop_editor();
            session.mouse.interrupt();
            session.pending_input = None;
            session.login_attempt = None;
            session.login_followup = None;
            session.view.login_guidance = login::Guidance::Idle;
            session.navigation_job = None;
            session.view.destination = NavigationProgress::Idle;
            session.screen.release_synchronized_output();
            session.output.track(None, Instant::now());
        }
    }
}

impl Session {
    fn ui_controls(&mut self, controls: super::SessionControls) {
        if let Some((operation, through)) = controls.cancel_through {
            self.cancel_navigation(operation, through);
        }
        if let Some(gate) = controls.keep_alive
            && gate.stamp.generation == self.view.generation
        {
            let now = Instant::now();
            if self.keep_alive_interruptions != gate.interruptions {
                self.keep_alive_interruptions = gate.interruptions;
                self.idle.activity(now);
            }
            self.idle
                .gate(gate.stamp, gate.ready && gate.stamp == self.stamp(), now);
            self.dirty = true;
        }
    }
    fn stop_editor(&mut self) {
        if let Some(job) = self.editor_job.take() {
            let _ = job.reply.send(Err(job.flow.stopped()));
            self.dirty = true;
        }
    }
    async fn advance_editor(&mut self, now: Instant) {
        let Some(mut job) = self.editor_job.take() else {
            return;
        };
        if job.reply.is_closed()
            || now >= job.deadline
            || now >= job.step_deadline
            || job.steps >= 16384
            || self.view.phase != Phase::Connected
        {
            let _ = job.reply.send(Err(job.flow.stopped()));
            self.dirty = true;
            return;
        }
        if now < job.quiet_until
            || !self.screen.control_complete()
            || self.screen.synchronized_since().is_some()
        {
            self.editor_job = Some(job);
            return;
        }
        match job.flow.next(&self.screen.frame()) {
            Ok(EditorAction::Send(bytes)) => {
                if bytes.len()
                    > if matches!(job.flow, EditorFlow::Source(_)) {
                        crate::drafts::MAX_BODY * 2 + 8
                    } else {
                        crate::input::MAX_INPUT_BYTES
                    }
                {
                    let _ = job.reply.send(Err(job.flow.stopped()));
                    return;
                }
                job.steps += 1;
                job.step_deadline = now + Duration::from_secs(5);
                self.idle.activity(now);
                match self.write_input(&bytes).await {
                    Ok(()) => self.editor_job = Some(job),
                    Err(error) => {
                        let _ = job.reply.send(Err(error));
                    }
                }
                self.dirty = true;
            }
            Ok(EditorAction::Wait) => self.editor_job = Some(job),
            Ok(EditorAction::Done(snapshot)) => {
                if let Some(snapshot) = snapshot {
                    self.view.draft_source = Some(std::sync::Arc::new(snapshot));
                }
                self.publish();
                let _ = job.reply.send(Ok(()));
                self.dirty = true;
            }
            Err(error) => {
                let _ = job.reply.send(Err(job.flow.failure(error)));
                self.dirty = true;
            }
        }
    }
    fn new(
        screen: Screen,
        endpoint: String,
        updates: watch::Sender<View>,
        timing: liveness::Timing,
    ) -> Self {
        let view = updates.borrow().clone();
        Self {
            account_identity: login::AccountIdentity::default(),
            mouse: crate::mouse::input::State::default(),
            screen,
            endpoint,
            view,
            updates,
            timing,
            socket: None,
            dialing: None,
            framing: telnet::Framing::default(),
            dirty: false,
            pending_input: None,
            reading_trail: crate::reading_notice::Trail::default(),
            login_attempt: None,
            login_followup: None,
            navigation_job: None,
            editor_job: None,
            draft_post: None,
            navigation_serial: 0,
            navigation_cancelled: None,
            visits: crate::recent_boards::Visits::default(),
            visit_serial: 0,
            last_close: CloseOutcome::NoConnection,
            idle: liveness::Idle::new(Instant::now(), timing),
            keep_alive_interruptions: 0,
            output: output::Deadline::default(),
        }
    }

    /// The authoritative screen may be newer than the last published View.
    fn stamp(&self) -> Stamp {
        Stamp {
            revision: self.screen.revision(),
            ..self.view.stamp()
        }
    }
    fn mouse_context(&self) -> crate::mouse::input::Context {
        let connected = self.view.phase == Phase::Connected && self.socket.is_some();
        let (cols, rows) = self.screen.dimensions();
        crate::mouse::input::Context {
            stamp: self.stamp(),
            modes: if connected {
                self.screen.mouse_modes()
            } else {
                crate::mouse::Modes::default()
            },
            ready: connected
                && self.screen.control_complete()
                && self.login_attempt.is_none()
                && self.login_followup.is_none()
                && self.navigation_job.is_none()
                && self.editor_job.is_none()
                && matches!(self.pending_input, None | Some(PendingInput::Mouse { .. })),
            cols,
            rows,
        }
    }
    fn sync_mouse(&mut self) {
        let context = self.mouse_context();
        self.mouse.observe(context, Instant::now());
        self.view.mouse = self.mouse.snapshot(context);
    }
    fn mouse_controls(&mut self, controls: mouse_control::Controls) {
        self.sync_mouse();
        if let Some(preference) = controls
            .preference
            .filter(|p| p.generation == self.view.generation)
        {
            self.mouse.enable(preference.serial, preference.enabled);
        }
        if let Some(revoke) = controls
            .revoke
            .filter(|r| r.generation == self.view.generation)
        {
            self.mouse.revoke(revoke.serial, None);
        }
        if let Some(cancel) = controls
            .cancel
            .filter(|c| c.lease.stamp.generation == self.view.generation)
        {
            self.mouse.revoke(cancel.serial, Some(cancel.lease));
        }
        self.sync_mouse();
        self.dirty = true;
    }
    async fn mouse_report(&mut self, event: crate::mouse::input::Event) {
        // Like manual keys, late pointer events cannot overwrite a close reason.
        if self.view.phase != Phase::Connected
            || self.socket.is_none()
            || event.lease.stamp.generation != self.view.generation
        {
            return;
        }
        self.clear_answered_input();
        match self
            .mouse
            .accept(self.mouse_context(), event, Instant::now())
        {
            Ok(bytes) => {
                self.idle.activity(Instant::now());
                self.sync_mouse();
                if self.write_input(&bytes).await.is_ok()
                    && event.report.action == crate::mouse::Action::Press
                {
                    // The station discards KEY_MOUSE_RELEASE; it does not owe
                    // a redraw for an up edge. Preserve, never extend, a press wait.
                    self.pending_input = Some(PendingInput::Mouse {
                        revision: self.screen.revision(),
                        deadline: Instant::now() + self.timing.response_timeout,
                    });
                }
            }
            Err(error) => self.view.message = error.message(),
        }
        self.dirty = true;
    }

    async fn mouse_sample(&mut self, sample: crate::mouse::input::Sample) {
        use crate::mouse::input::{SampleOutcome, SampleReport};
        if self.view.phase != Phase::Connected
            || self.socket.is_none()
            || sample.lease.stamp.generation != self.view.generation
        {
            return;
        }
        self.clear_answered_input();
        match self
            .mouse
            .accept_sample(self.mouse_context(), sample, Instant::now())
        {
            Ok(SampleOutcome::Bytes(bytes)) => {
                self.idle.activity(Instant::now());
                self.sync_mouse();
                let effect = match sample.report {
                    SampleReport::Motion(_) => InputEffect::PointerMotion,
                    SampleReport::Wheel(_) => InputEffect::Command,
                };
                if self.send_input(&bytes, effect).await.is_ok()
                    && matches!(sample.report, SampleReport::Wheel(_))
                    && self.pending_input.is_none()
                {
                    // Hover/motion need not redraw. Wheel may wait for a reply,
                    // but neither sample extends an existing press/wheel wait.
                    self.pending_input = Some(PendingInput::Mouse {
                        revision: self.screen.revision(),
                        deadline: Instant::now() + self.timing.response_timeout,
                    });
                }
            }
            Ok(SampleOutcome::SameCell | SampleOutcome::RateLimited) => {}
            Err(error) => self.view.message = error.message(),
        }
        self.dirty = true;
    }

    /// Returns true only when the command closes this worker.
    async fn command(&mut self, command: Option<Command>) -> bool {
        match command {
            Some(Command::MouseRevoke { generation, reply }) => {
                let result = if generation == self.view.generation {
                    self.publish();
                    Ok(())
                } else {
                    Err(crate::msg!("station-mouse-stale"))
                };
                let _ = reply.send(result);
            }
            Some(Command::Mouse(event)) => self.mouse_report(event).await,
            Some(Command::MouseSample(sample)) => self.mouse_sample(sample).await,
            Some(Command::KeepAlive(enabled)) => self.keep_alive(enabled),
            Some(Command::Connect) => self.connect(),
            Some(Command::SwitchSite(target)) => {
                self.disconnect().await;
                self.endpoint = target.endpoint.as_str().to_owned();
                self.screen.set_encoding(target.encoding);
                self.view.site = target;
                self.keep_alive(self.view.site.ptt_features());
                self.connect();
            }
            Some(Command::Disconnect) => self.disconnect().await,
            Some(Command::Input { generation, bytes }) => {
                let _ = self.input(generation, &bytes).await;
            }
            Some(Command::Paste {
                stamp,
                bytes,
                reply,
            }) => {
                if !reply.is_closed() {
                    let result = if self.view.phase == Phase::Connected
                        && self.stamp() == stamp
                        && self.screen.synchronized_since().is_none()
                    {
                        self.input(stamp.generation, &bytes).await
                    } else {
                        Err(crate::msg!("paste-stale"))
                    };
                    let _ = reply.send(result);
                }
            }
            Some(Command::DraftSource {
                stamp,
                replacement,
                reply,
            }) => {
                if !reply.is_closed() {
                    let result = (|| {
                        self.clear_answered_input();
                        let lease = self
                            .draft_post
                            .as_ref()
                            .filter(|l| {
                                l.stamp.generation == stamp.generation && Instant::now() < l.expires
                            })
                            .ok_or(crate::msg!("draft-transfer-stopped"))?;
                        if self.view.site != lease.scope.site
                            || !self
                                .view
                                .account
                                .as_ref()
                                .is_some_and(|a| a.eq_ignore_ascii_case(&lease.scope.account))
                            || stamp != self.stamp()
                            || self.view.phase != Phase::Connected
                            || self.socket.is_none()
                            || self.pending_input.is_some()
                            || self.editor_job.is_some()
                            || self.navigation_job.is_some()
                            || self.login_attempt.is_some()
                            || self.login_followup.is_some()
                            || self.screen.synchronized_since().is_some()
                            || self.mouse.snapshot(self.mouse_context()).route
                                != crate::mouse::input::Route::Local
                        {
                            return Err(crate::msg!("draft-transfer-stopped"));
                        }
                        if let Some(r) = &replacement
                            && self.view.draft_source.as_deref() != Some(&r.baseline)
                        {
                            return Err(crate::msg!("draft-transfer-stopped"));
                        }
                        crate::editor_source::Flow::new(
                            &self.screen.frame(),
                            lease.scope.clone(),
                            replacement,
                        )
                    })();
                    match result {
                        Ok(flow) => {
                            let now = Instant::now();
                            self.mouse.intervene();
                            self.editor_job = Some(EditorJob {
                                flow: EditorFlow::Source(flow),
                                reply,
                                deadline: now + Duration::from_secs(180),
                                step_deadline: now + Duration::from_secs(5),
                                quiet_until: now,
                                steps: 0,
                            });
                            self.dirty = true;
                        }
                        Err(e) => {
                            let _ = reply.send(Err(e));
                        }
                    }
                }
            }
            Some(Command::EditorColor {
                stamp,
                selection,
                color,
                reply,
            }) => {
                if !reply.is_closed() {
                    let result = (|| {
                        self.clear_answered_input();
                        if self.stamp() != stamp
                            || self.view.phase != Phase::Connected
                            || self.socket.is_none()
                            || !self.view.site.ptt_features()
                            || self.pending_input.is_some()
                            || self.editor_job.is_some()
                            || self.navigation_job.is_some()
                            || self.login_attempt.is_some()
                            || self.login_followup.is_some()
                            || self.screen.synchronized_since().is_some()
                            || self.mouse.snapshot(self.mouse_context()).route
                                != crate::mouse::input::Route::Local
                        {
                            return Err(crate::msg!("editor-color-stale"));
                        }
                        crate::editor_color::Flow::new(&self.screen.frame(), &selection, color)
                    })();
                    match result {
                        Ok(flow) => {
                            let now = Instant::now();
                            self.mouse.intervene();
                            self.editor_job = Some(EditorJob {
                                flow: EditorFlow::Color(flow),
                                reply,
                                deadline: now + Duration::from_secs(180),
                                step_deadline: now + Duration::from_secs(5),
                                quiet_until: now,
                                steps: 0,
                            });
                            self.dirty = true;
                        }
                        Err(error) => {
                            let _ = reply.send(Err(error));
                        }
                    }
                }
            }
            Some(Command::CancelLogin) => {
                self.login_attempt = None;
                self.login_followup = None;
                self.view.login_guidance = login::Guidance::Idle;
                self.view.message = crate::msg!("login-cancelled");
                self.dirty = true;
            }
            Some(Command::GoTo {
                sequence,
                stamp,
                destination,
                reply,
            }) => {
                if !reply.is_closed() {
                    let result = self.go_to(stamp, sequence, destination).await;
                    let started = result.is_ok();
                    if reply.send(result).is_err() && started {
                        self.cancel_navigation(stamp, sequence);
                    }
                }
            }
            Some(Command::Login {
                stamp,
                credentials,
                reply,
            }) => {
                if !reply.is_closed() {
                    let result = self.login(stamp, credentials).await;
                    self.dirty = true;
                    let _ = reply.send(result);
                }
            }
            Some(Command::Navigate {
                stamp,
                intent,
                source,
                cancellation,
                reply,
            }) => {
                // An expired request must never execute later from the queue.
                if !reply.is_closed() {
                    let result = if cancellation.is_some_and(|cancel| cancel.cancelled()) {
                        Err(navigation::Error::Stale.to_string())
                    } else {
                        self.navigate(stamp, intent, source).await
                    };
                    let _ = reply.send(result);
                }
            }
            Some(Command::Shutdown(done)) => {
                let outcome = self.stop().await;
                let _ = done.send(if outcome == CloseOutcome::NoConnection {
                    self.last_close
                } else {
                    outcome
                });
                return true;
            }
            None => {
                self.stop().await;
                return true;
            }
        }
        false
    }

    fn connect(&mut self) {
        if self.socket.is_some() || self.dialing.is_some() {
            return;
        }
        self.last_close = CloseOutcome::NoConnection;
        self.login_attempt = None;
        self.login_followup = None;
        self.view.login_guidance = login::Guidance::Idle;
        self.navigation_job = None;
        self.view.destination = NavigationProgress::Idle;
        self.view.generation = self.view.generation.saturating_add(1);
        self.view.board_visit = None;
        self.idle.activity(Instant::now());
        self.view.keep_alive_sent = 0;
        self.view.keep_alive_failure = None;
        self.screen.reset_session();
        self.output.track(None, Instant::now());
        self.framing = telnet::Framing::default();
        self.view.received = 0;
        self.pending_input = None;
        self.view.input_epoch = 0;
        self.view.input_pending = false;
        self.view.phase = Phase::Connecting;
        self.sync_mouse();
        self.view.message = if self.view.site.ptt_features() {
            crate::msg!("status-connecting")
        } else {
            crate::msg!(
                "site-connecting",
                address = self.view.site.endpoint.as_str()
            )
        };
        self.dialing = Some(tokio::spawn(transport::dial(self.endpoint.clone())));
        self.dirty = true;
    }

    async fn stop(&mut self) -> CloseOutcome {
        self.stop_editor();
        self.mouse.interrupt();
        let context = crate::mouse::input::Context {
            ready: false,
            modes: crate::mouse::Modes::default(),
            ..self.mouse_context()
        };
        self.mouse.observe(context, Instant::now());
        self.view.mouse = self.mouse.snapshot(context);
        self.account_identity = login::AccountIdentity::default();
        self.view.account = None;
        self.draft_post = None;
        self.view.draft_post_scope = None;
        self.view.draft_source = None;
        self.updates.send_replace(self.view.clone());
        transport::stop(&mut self.socket, &mut self.dialing).await
    }

    async fn disconnect(&mut self) {
        self.login_attempt = None;
        self.login_followup = None;
        self.view.login_guidance = login::Guidance::Idle;
        self.navigation_job = None;
        self.view.destination = NavigationProgress::Idle;
        self.idle.activity(Instant::now());
        self.view.generation = self.view.generation.saturating_add(1);
        self.pending_input = None;
        self.view.input_pending = false;
        self.last_close = self.stop().await;
        self.view.phase = Phase::Disconnected;
        self.view.message = match self.last_close {
            CloseOutcome::Acknowledged => crate::msg!("disconnect-acknowledged"),
            CloseOutcome::TransportClosed => crate::msg!("disconnect-transport-closed"),
            CloseOutcome::PeerClosedWithoutReply => {
                crate::msg!("disconnect-peer-ended")
            }
            CloseOutcome::NoConnection => crate::msg!("disconnect-no-connection"),
            CloseOutcome::Unconfirmed => crate::msg!("disconnect-unconfirmed"),
        };
        self.dirty = true;
    }

    fn connected(&mut self, result: Result<Result<Socket, String>, tokio::task::JoinError>) {
        self.dialing = None;
        match result {
            Ok(Ok(connection)) => {
                self.socket = Some(connection);
                self.view.phase = Phase::Connected;
                self.view.message = if self.view.site.ptt_features() {
                    crate::msg!("status-connected")
                } else {
                    crate::msg!("site-connected", address = self.view.site.endpoint.as_str())
                };
            }
            Ok(Err(error)) => self.fail(error),
            Err(error) => self.fail(crate::msg!(
                "connection-task-failed",
                error = error.to_string()
            )),
        }
        // Publish the lifecycle transition before receiving bytes. A fast peer
        // can negotiate mouse modes before the next coalesced frame tick; those
        // pending-output notifications must retain this generation and phase.
        self.publish();
    }

    fn fail(&mut self, error: String) {
        self.mouse.interrupt();
        self.socket = None;
        self.view.phase = Phase::Error;
        self.view.message = error;
    }

    /// Explicit input advances the command epoch once; passive cell motion does
    /// not invalidate the next click on the same painted frame.
    async fn write_input(&mut self, bytes: &[u8]) -> Result<(), String> {
        self.send_input(bytes, InputEffect::Command).await
    }

    /// One serialized socket path. Only the Telnet-framed transports escape IAC.
    async fn send_input(&mut self, bytes: &[u8], effect: InputEffect) -> Result<(), String> {
        self.sync_mouse();
        let Some(socket) = self.socket.as_mut() else {
            return Err(navigation::Error::Disconnected.to_string());
        };
        if effect == InputEffect::Command {
            self.reading_trail.sent(self.view.generation, bytes);
            self.view.input_epoch = self.view.input_epoch.saturating_add(1);
            self.view.input_pending = true;
            self.view.keep_alive_ready = false;
        }
        // Publish explicit-command lease invalidation before the write. Passive
        // motion retains the command epoch and cannot steal a following click.
        self.updates.send_replace(self.view.clone());
        let bytes = if socket.uses_telnet_framing() {
            telnet::escape(bytes)
        } else {
            bytes.to_vec()
        };
        match transport::send(socket, Message::Binary(bytes.into())).await {
            Ok(()) => Ok(()),
            Err(error) => {
                self.fail(error.clone());
                Err(error)
            }
        }
    }

    fn wait_for_input(&mut self, streaming: bool) {
        self.pending_input = Some(PendingInput::Manual {
            revision: self.screen.revision(),
            deadline: Instant::now() + self.timing.response_timeout,
            streaming,
            list_refresh: None,
        });
    }

    fn has_list_refresh(&self) -> bool {
        matches!(
            self.pending_input,
            Some(PendingInput::Manual {
                list_refresh: Some(_),
                ..
            })
        )
    }

    async fn refresh_unanswered_list_move(&mut self, now: Instant) {
        self.clear_answered_input();
        let Some(PendingInput::Manual {
            list_refresh,
            deadline,
            ..
        }) = &mut self.pending_input
        else {
            return;
        };
        if !list_refresh
            .as_ref()
            .is_some_and(|refresh| now >= refresh.due)
        {
            return;
        }
        // Consume once even when the original permission no longer holds.
        // This redraw is never a replay of the user's movement.
        let Some(refresh) = list_refresh.take() else {
            return;
        };
        if now >= *deadline {
            return;
        }
        if refresh.stamp != self.stamp()
            || self.socket.is_none()
            || self.view.phase != Phase::Connected
            || !self.view.site.ptt_features()
            || self.login_attempt.is_some()
            || self.login_followup.is_some()
            || self.navigation_job.is_some()
            || self.screen.synchronized_since().is_some()
            || !self.screen.frame().control_complete
            || self.mouse.snapshot(self.mouse_context()).route != crate::mouse::input::Route::Local
            || !matches!(
                self.view.context(),
                Context::ArticleList { .. } | Context::BoardList { .. }
            )
        {
            return;
        }
        self.idle.activity(now);
        if self.write_input(liveness::REFRESH).await.is_ok() {
            // Wait for the real redraw; no local unlock against an old page.
            self.wait_for_input(false);
        }
        self.dirty = true;
    }

    async fn advance_adjacent(&mut self, now: Instant) {
        let Some(PendingInput::Adjacent {
            revision,
            deadline,
            epoch,
            down,
        }) = self.pending_input
        else {
            return;
        };
        if now >= deadline
            || self.view.input_epoch != epoch
            || self.view.phase != Phase::Connected
            || !self.view.site.ptt_features()
            || self.mouse.snapshot(self.mouse_context()).route != crate::mouse::input::Route::Local
        {
            self.pending_input = None;
            if now >= deadline {
                self.view.message = crate::msg!("input-unanswered");
            }
            self.dirty = true;
            return;
        }
        let frame = self.screen.frame();
        if frame.revision == revision
            || self.screen.synchronized_since().is_some()
            || !frame.control_complete
        {
            return;
        }
        let Context::ArticleReading {
            first_line,
            percent,
            ..
        } = self.context_of(&frame)
        else {
            return;
        };
        if !(if down {
            percent == 100
        } else {
            first_line == 1
        }) {
            return;
        }
        // Consume the positioning step before writing. The intermediate page
        // stays input-pending; no article cache or preload may consume it.
        self.pending_input = None;
        if self
            .write_input(if down { b"\x1b[B" } else { b"\x1b[A" })
            .await
            .is_ok()
        {
            self.wait_for_input(false);
        }
        self.dirty = true;
    }

    async fn input(&mut self, generation: u64, bytes: &[u8]) -> Result<(), String> {
        self.login_attempt = None;
        // Preserve the peer/transport's last reason when typing after closure.
        if self.socket.is_none() && self.view.generation > 0 {
            return Err(crate::msg!("input-stale"));
        }
        if generation != self.view.generation || self.socket.is_none() {
            self.view.message = crate::msg!("input-stale");
            self.dirty = true;
            return Err(self.view.message.clone());
        }
        if bytes == [16] {
            self.draft_post = crate::board_navigation::current_board(&self.screen.frame())
                .zip(self.view.account.clone())
                .filter(|_| {
                    self.view.site.ptt_features()
                        && !self.view.input_pending
                        && !self.view.output_pending
                })
                .map(|(board, account)| DraftPost {
                    stamp: self.stamp(),
                    scope: crate::drafts::Scope {
                        site: self.view.site.clone(),
                        account,
                        board,
                    },
                    expires: Instant::now() + Duration::from_secs(3600),
                });
            self.view.draft_source = None;
        } else if bytes.contains(&24) || bytes == [27] {
            self.draft_post = None;
            self.view.draft_source = None;
        }
        self.stop_editor();
        self.mouse.intervene();
        if self.navigation_job.is_some() {
            self.stop_navigation(crate::msg!("navigation-job-cancelled"));
        }
        self.idle.activity(Instant::now());
        let sent = self.write_input(bytes).await;
        if sent.is_ok() {
            self.wait_for_input(false);
            if bytes.contains(&b'\r')
                && let Some(state) = self
                    .login_followup
                    .as_mut()
                    .and_then(|followup| followup.submitted_code(self.screen.revision()))
            {
                self.show_login_guidance(state);
            }
        }
        self.dirty = true;
        sent
    }

    async fn login(&mut self, stamp: Stamp, credentials: Credentials) -> Result<(), String> {
        self.stop_editor();
        if !self.view.site.ptt_features() {
            return Err(crate::msg!("site-ptt-only"));
        }
        if self.view.phase != Phase::Connected || self.socket.is_none() || stamp != self.stamp() {
            return Err(crate::msg!("login-stale"));
        }
        if self.login_attempt.is_some()
            || self.navigation_job.is_some()
            || self.pending_input.is_some()
            || login::prompt(&self.screen.frame()) != Some(Prompt::Account)
        {
            return Err(crate::msg!("login-not-account-prompt"));
        }
        self.idle.activity(Instant::now());
        self.mouse.intervene();
        self.write_input(&credentials.account_input()).await?;
        self.login_followup = None;
        self.view.login_guidance = login::Guidance::Idle;
        self.login_attempt = Some(LoginAttempt {
            credentials,
            deadline: Instant::now() + Duration::from_secs(15),
        });
        self.view.message = crate::msg!("login-await-password");
        Ok(())
    }

    async fn go_to(
        &mut self,
        stamp: Stamp,
        sequence: u64,
        target: Destination,
    ) -> Result<(), String> {
        self.stop_editor();
        if !self.view.site.ptt_features() {
            return Err(crate::msg!("site-ptt-only"));
        }
        if self.view.phase != Phase::Connected || self.socket.is_none() || stamp != self.stamp() {
            return Err(navigation::Error::Stale.to_string());
        }
        if self.navigation_job.is_some()
            || self.login_attempt.is_some()
            || self.login_followup.is_some()
        {
            return Err(crate::msg!("navigation-job-busy"));
        }
        self.clear_answered_input();
        if self.pending_input.is_some() {
            return Err(navigation::Error::AwaitingScreen.to_string());
        }
        if self.navigation_cancelled.is_some_and(|(old, limit)| {
            old.generation == stamp.generation
                && sequence <= limit
                && super::stamp_order(stamp) <= super::stamp_order(old)
        }) {
            return Err(crate::msg!("navigation-job-cancelled"));
        }
        let frame = self.screen.frame();
        let context = self.context_of(&frame);
        let start = Flow::begin(&frame, &context, target.clone(), Instant::now())?;
        self.mouse.intervene();
        self.navigation_serial = self.navigation_serial.saturating_add(1);
        match start {
            navigation_job::Start::Reached(target) => {
                self.reached_destination(self.navigation_serial, stamp, target)
            }
            navigation_job::Start::Run { flow, bytes } => {
                self.view.destination = NavigationProgress::Active {
                    serial: self.navigation_serial,
                    target: target.clone(),
                    operation: stamp,
                };
                self.view.message = match &target {
                    Destination::Board { board } => {
                        crate::msg!("board-switch-active", board = board.as_str())
                    }
                    Destination::Article(article) => crate::msg!(
                        "article-open-active",
                        board = article.board().as_str(),
                        aid = article.aid().as_str()
                    ),
                    Destination::ListArticle { .. } => crate::msg!("bookmarks-list-loading"),
                    Destination::Refresh { .. } => crate::msg!("article-updates-refreshing"),
                };
                self.navigation_job = Some(NavigationJob {
                    flow,
                    operation: stamp,
                    sequence,
                    serial: self.navigation_serial,
                    epoch: self.view.input_epoch,
                });
                self.send_navigation_step(&bytes).await?;
            }
        }
        self.dirty = true;
        Ok(())
    }

    async fn send_navigation_step(&mut self, bytes: &[u8]) -> Result<(), String> {
        self.idle.activity(Instant::now());
        match self.write_input(bytes).await {
            Ok(()) => {
                if let Some(job) = self.navigation_job.as_mut() {
                    job.epoch = self.view.input_epoch;
                }
                self.wait_for_input(false);
                self.dirty = true;
                Ok(())
            }
            Err(error) => {
                self.stop_navigation(error.clone());
                Err(error)
            }
        }
    }

    async fn advance_navigation(&mut self, now: Instant) {
        let Some(job) = self.navigation_job.as_ref() else {
            return;
        };
        if job.operation.generation != self.view.generation || job.epoch != self.view.input_epoch {
            self.stop_navigation(crate::msg!("navigation-job-cancelled"));
            return;
        }
        if self.screen.synchronized_since().is_some()
            || !job.flow.needs_frame(self.screen.revision())
        {
            return;
        }
        let frame = self.screen.frame();
        let context = self.context_of(&frame);
        let Some(job) = self.navigation_job.as_mut() else {
            return;
        };
        let serial = job.serial;
        let operation = job.operation;
        match job.flow.observe(&frame, &context, now) {
            Ok(navigation_job::Advance::Wait) => {}
            Ok(navigation_job::Advance::Send(bytes)) => {
                let _ = self.send_navigation_step(&bytes).await;
            }
            Ok(navigation_job::Advance::Reached(target)) => {
                self.reached_destination(serial, operation, target)
            }
            Err(error) => self.stop_navigation(error.to_string()),
        }
    }

    fn reached_destination(&mut self, serial: u64, operation: Stamp, target: Destination) {
        self.navigation_job = None;
        self.view.message = match &target {
            Destination::Board { board } => {
                crate::msg!("board-switch-reached", board = board.as_str())
            }
            Destination::Article(article) => crate::msg!(
                "article-open-reached",
                board = article.board().as_str(),
                aid = article.aid().as_str()
            ),
            Destination::ListArticle { .. } => crate::msg!("bookmarks-list-loading"),
            Destination::Refresh { .. } => crate::msg!("article-updates-refreshing"),
        };
        self.view.destination = NavigationProgress::Reached {
            serial,
            operation,
            target,
        };
        self.dirty = true;
    }

    fn cancel_navigation(&mut self, operation: Stamp, through: u64) {
        if operation.generation != self.view.generation {
            return;
        }
        if self.navigation_cancelled.is_none_or(|(old, limit)| {
            (super::stamp_order(operation), through) > (super::stamp_order(old), limit)
        }) {
            self.navigation_cancelled = Some((operation, through));
        }
        if self.navigation_job.as_ref().is_some_and(|job| {
            job.operation.generation == operation.generation
                && job.sequence <= through
                && super::stamp_order(job.operation) <= super::stamp_order(operation)
        }) {
            self.stop_navigation(crate::msg!("navigation-job-cancelled"));
        }
    }

    fn stop_navigation(&mut self, message: String) {
        if self.navigation_job.take().is_none() {
            return;
        }
        self.view.destination = NavigationProgress::Idle;
        self.view.message = message;
        if self
            .pending_input
            .as_ref()
            .is_some_and(|pending| pending.expired(Instant::now()))
        {
            self.pending_input = None;
        }
        self.dirty = true;
    }

    async fn navigate(
        &mut self,
        stamp: Stamp,
        intent: Intent,
        source: navigation::Source,
    ) -> Result<(), String> {
        self.stop_editor();
        if !self.view.site.ptt_features() {
            return Err(crate::msg!("site-ptt-only"));
        }
        if source == navigation::Source::Pointer
            && self.mouse.snapshot(self.mouse_context()).route != crate::mouse::input::Route::Local
        {
            return Err(crate::msg!("station-mouse-local-blocked"));
        }
        self.login_attempt = None;
        let keyboard = source == navigation::Source::Keyboard;
        if stamp == self.stamp() && self.navigation_job.is_some() {
            self.stop_navigation(crate::msg!("navigation-job-cancelled"));
        }
        let context = self.context_of(&self.screen.frame());
        let list = matches!(
            context,
            Context::MainMenu { .. }
                | Context::SystemMenu { .. }
                | Context::DocumentList { .. }
                | Context::BoardList { .. }
                | Context::ArticleList { .. }
                | Context::CommandHelp { .. }
        );
        let list_move = list
            && matches!(
                intent,
                Intent::First
                    | Intent::Last
                    | Intent::NextPage
                    | Intent::PreviousPage
                    | Intent::Lines { .. }
            );
        // Boundary moves can have no redraw. Only explicit keyboard movement
        // may continue, and a forward/back transition gates the next operation.
        let continuation = matches!(intent, Intent::Lines { .. })
            || list_move
            || (list && matches!(intent, Intent::Forward | Intent::Back));
        let streaming = keyboard
            && continuation
            && matches!(
                self.pending_input,
                Some(PendingInput::Manual {
                    streaming: true,
                    ..
                })
            );
        if stamp.generation != self.view.generation
            || self.socket.is_none()
            || self.view.phase != Phase::Connected
        {
            return Err(navigation::Error::Disconnected.to_string());
        }
        if stamp.revision != self.screen.revision()
            || (!streaming && stamp.input_epoch != self.view.input_epoch)
        {
            return Err(navigation::Error::Stale.to_string());
        }
        if !streaming
            && self
                .pending_input
                .as_ref()
                .is_some_and(|p| p.revision() == self.screen.revision())
        {
            return Err(navigation::Error::AwaitingScreen.to_string());
        }
        let mut bytes = navigation::plan(&context, intent).map_err(|e| e.to_string())?;
        let adjacent = if let Intent::AdjacentArticle { down } = intent {
            let Context::ArticleReading {
                first_line,
                percent,
                ..
            } = context
            else {
                return Err(navigation::Error::Unavailable.to_string());
            };
            let at_edge = if down {
                percent == 100
            } else {
                first_line == 1
            };
            bytes = if at_edge {
                if down {
                    b"\x1b[B".to_vec()
                } else {
                    b"\x1b[A".to_vec()
                }
            } else if down {
                b"\x1b[F".to_vec()
            } else {
                b"\x1b[H".to_vec()
            };
            (!at_edge).then_some(down)
        } else {
            None
        };
        self.mouse.intervene();
        self.dirty = true;
        if bytes.is_empty() {
            return Ok(());
        }
        self.idle.activity(Instant::now());
        let result = self.write_input(&bytes).await;
        if result.is_ok() {
            self.wait_for_input(keyboard && (list_move || matches!(intent, Intent::Lines { .. })));
            if let Some(down) = adjacent {
                self.pending_input = Some(PendingInput::Adjacent {
                    revision: self.screen.revision(),
                    deadline: Instant::now() + self.timing.response_timeout,
                    epoch: self.view.input_epoch,
                    down,
                });
            }
            if !keyboard
                && list_move
                && matches!(
                    context,
                    Context::ArticleList { .. } | Context::BoardList { .. }
                )
            {
                let refresh = ListRefresh {
                    stamp: self.stamp(),
                    due: Instant::now() + Duration::from_millis(350),
                };
                if let Some(PendingInput::Manual { list_refresh, .. }) = &mut self.pending_input {
                    *list_refresh = Some(refresh);
                }
            }
        }
        self.dirty = true;
        result
    }

    async fn receive(&mut self, incoming: Option<Result<Message, SocketError>>) {
        match incoming {
            Some(Ok(Message::Binary(bytes))) => self.receive_bytes(&bytes).await,
            Some(Ok(Message::Text(_))) => self.fail(crate::msg!("connection-text-frame")),
            Some(Ok(Message::Ping(payload))) => {
                if let Some(socket) = self.socket.as_mut()
                    && let Err(error) = transport::send(socket, Message::Pong(payload)).await
                {
                    self.fail(error);
                }
            }
            Some(Ok(Message::Pong(_))) => {}
            Some(Ok(Message::Close(frame))) => {
                // Reading queued the peer's close acknowledgement; flush it before drop.
                self.last_close = if let Some(mut socket) = self.socket.take() {
                    match timeout(Duration::from_secs(2), socket.flush()).await {
                        Ok(Ok(())) => CloseOutcome::Acknowledged,
                        _ => CloseOutcome::Unconfirmed,
                    }
                } else {
                    CloseOutcome::Unconfirmed
                };
                self.view.phase = Phase::Disconnected;
                self.view.message = match frame {
                    Some(frame) if frame.reason.is_empty() => {
                        crate::msg!("peer-closed-code", value1 = u16::from(frame.code))
                    }
                    Some(frame) => crate::msg!(
                        "peer-closed-reason",
                        value1 = u16::from(frame.code),
                        value2 = frame.reason.to_string()
                    ),
                    None => crate::msg!("peer-closed-no-reason"),
                };
            }
            None => {
                self.socket = None;
                self.view.phase = Phase::Disconnected;
                self.view.message = crate::msg!("peer-ended");
            }
            Some(Err(error)) => self.fail(crate::msg!(
                "connection-interrupted",
                error = error.to_string()
            )),
            Some(Ok(_)) => {}
        }
        self.dirty = true;
    }

    async fn receive_bytes(&mut self, bytes: &[u8]) {
        self.view.received = self.view.received.saturating_add(bytes.len());
        let (display, reply) = if self.socket.as_ref().is_none_or(Socket::uses_telnet_framing) {
            self.framing.feed(bytes, 80, 24)
        } else {
            (bytes.to_vec(), Vec::new())
        };
        if !display.is_empty()
            && let Some(job) = &mut self.editor_job
        {
            job.quiet_until = Instant::now() + Duration::from_millis(32);
        }
        self.screen.feed(&display);
        if self.login_attempt.is_some() {
            self.view.account = self.account_identity.observe(
                self.view.generation,
                self.view.phase == Phase::Connected && self.view.site.ptt_features(),
                &self.screen.frame(),
            );
        }
        self.sync_mouse();
        self.output
            .track(self.screen.synchronized_since(), Instant::now());
        if !display.is_empty() {
            // Revoke leases before awaiting any write and before the UI reads
            // this change. The retained frame may still be visible until flush.
            self.view.output_pending = true;
            let mouse = self.view.mouse;
            self.updates.send_modify(|view| {
                view.output_pending = true;
                view.mouse = mouse;
            });
        }
        if !reply.is_empty()
            && let Some(socket) = self.socket.as_mut()
            && let Err(error) = transport::send(socket, Message::Binary(reply.into())).await
        {
            self.fail(error);
        }
        self.continue_login().await;
    }

    async fn continue_login(&mut self) {
        if self.login_attempt.as_ref().is_some_and(|attempt| {
            login::password_prompt(&self.screen.frame(), &attempt.credentials.account)
        }) {
            if let Some(attempt) = self.login_attempt.take() {
                if Instant::now() < attempt.deadline && self.view.phase == Phase::Connected {
                    if self
                        .write_input(&attempt.credentials.password_input())
                        .await
                        .is_ok()
                    {
                        self.login_followup = Some(login::FollowUp::after_password(
                            self.screen.revision(),
                            Instant::now(),
                        ));
                        self.show_login_guidance(login::Guidance::Waiting);
                        self.wait_for_input(false);
                    }
                } else {
                    self.view.message = crate::msg!("login-password-timeout");
                }
            }
        } else if self.login_attempt.is_some()
            && !matches!(
                navigation::analyze(&self.screen.frame()),
                Context::Unknown { .. }
            )
        {
            self.login_attempt = None;
            self.view.message = crate::msg!("login-left-prompt");
        }
        self.observe_login(Instant::now());
    }

    fn show_login_guidance(&mut self, state: login::Guidance) {
        self.view.login_guidance = state;
        if let Some(message) = state.message() {
            self.view.message = message;
        }
        self.dirty = true;
    }

    fn observe_login(&mut self, now: Instant) {
        if let Some(state) = self
            .login_followup
            .as_mut()
            .and_then(|followup| followup.observe(&self.screen.frame(), now))
        {
            if !state.active() {
                self.login_followup = None;
            }
            self.show_login_guidance(state);
        }
    }

    fn keep_alive(&mut self, enabled: bool) {
        if let Some(failure) = self.view.keep_alive_failure.take()
            && self.view.message == failure
            && self.view.phase == Phase::Connected
        {
            self.view.message = if enabled {
                crate::msg!("status-keepalive-on")
            } else {
                crate::msg!("status-keepalive-off")
            };
        }
        self.idle.enable(enabled, Instant::now());
        self.view.keep_alive = enabled;
        self.dirty = true;
        if matches!(self.pending_input, Some(PendingInput::Refresh { .. })) {
            self.pending_input = None;
        }
    }

    /// The analysis of a frame, with a pmore notice page read through its
    /// inferred range. The trail takes the settled current screen as soon as
    /// any consumer looks, so automatic steps that run before `publish` see
    /// the same answer the view will carry.
    fn context_of(&mut self, frame: &crate::screen::Frame) -> Context {
        let resolved = if frame.revision == self.screen.revision()
            && self.screen.synchronized_since().is_none()
        {
            self.reading_trail.observe(self.view.generation, frame)
        } else {
            self.view.reading_notice
        };
        crate::reading_notice::context(
            navigation::analyze(frame),
            resolved,
            self.view.generation,
            frame,
        )
    }

    fn clear_answered_input(&mut self) {
        if self.screen.synchronized_since().is_some() {
            return;
        }
        if self.pending_input.as_ref().is_some_and(|p| {
            !matches!(p, PendingInput::Adjacent { .. }) && p.revision() != self.screen.revision()
        }) {
            self.pending_input = None;
        }
    }

    fn publish(&mut self) {
        self.clear_answered_input();
        self.sync_mouse();
        self.view.input_pending = (self.pending_input.is_some()
            || self.navigation_job.is_some()
            || self.editor_job.is_some())
            && self.view.phase == Phase::Connected;
        self.view.login_pending = self.login_attempt.is_some() || self.login_followup.is_some();
        self.view.output_pending = self.screen.synchronized_since().is_some();
        if !self.view.output_pending {
            self.view.frame = self.screen.frame();
            self.view.reading_notice = self
                .reading_trail
                .observe(self.view.generation, &self.view.frame);
            if self.view.site.ptt_features()
                && self.view.phase == Phase::Connected
                && let Some(board) = self.visits.observe(self.view.generation, &self.view.frame)
            {
                self.visit_serial = self.visit_serial.saturating_add(1);
                self.view.board_visit = Some(crate::recent_boards::BoardVisit {
                    generation: self.view.generation,
                    serial: self.visit_serial,
                    board,
                });
            }
        }
        self.view.keep_alive_ready = self.idle.ready(self.stamp())
            && self.socket.is_some()
            && !self.view.input_pending
            && !self.view.login_pending
            && !self.mouse.active()
            && self.view.context().allows_keepalive();
        if !self.view.output_pending || self.view.phase != Phase::Connected {
            self.view.account = self.account_identity.observe(
                self.view.generation,
                self.view.phase == Phase::Connected && self.view.site.ptt_features(),
                &self.view.frame,
            );
        }
        if self.draft_post.as_ref().is_some_and(|lease| {
            self.view.generation != lease.stamp.generation
                || self.view.phase != Phase::Connected
                || !self.view.output_pending
                    && self.view.frame.revision != lease.stamp.revision
                    && matches!(
                        self.view.context(),
                        Context::ArticleList { .. }
                            | Context::MainMenu { .. }
                            | Context::ArticleReading { .. }
                            | Context::BoardList { .. }
                    )
        }) {
            self.draft_post = None;
        }
        self.view.draft_post_scope = self.draft_post.as_ref().map(|p| p.scope.clone());
        if self.draft_post.is_none() {
            self.view.draft_source = None;
        }
        self.updates.send_replace(self.view.clone());
        self.dirty = false;
    }

    fn expire_login(&mut self, now: Instant) {
        self.observe_login(now);
        if self
            .login_attempt
            .as_ref()
            .is_some_and(|attempt| now >= attempt.deadline)
        {
            self.login_attempt = None;
            self.view.message = crate::msg!("login-expired");
            self.dirty = true;
        }
    }

    async fn refresh(&mut self, now: Instant) {
        self.clear_answered_input();
        if self.mouse.expire(now) {
            self.dirty = true;
        }
        if self.navigation_job.is_none()
            && self.pending_input.as_ref().is_some_and(|p| p.expired(now))
        {
            if matches!(self.pending_input, Some(PendingInput::Refresh { .. })) {
                self.idle.enable(false, now);
                self.view.keep_alive = false;
                self.view.message = crate::msg!("keepalive-unanswered");
                self.view.keep_alive_failure = Some(self.view.message.clone());
            } else if !matches!(self.pending_input, Some(PendingInput::Mouse { .. })) {
                self.view.message = crate::msg!("input-unanswered");
            }
            self.pending_input = None;
            self.dirty = true;
        }
        let stamp = self.stamp();
        if self.view.site.ptt_features()
            && self.socket.is_some()
            && self.view.phase == Phase::Connected
            && self.pending_input.is_none()
            && self.login_attempt.is_none()
            && self.login_followup.is_none()
            && self.navigation_job.is_none()
            && !self.mouse.active()
            && self.idle.due(now, stamp)
            && self.context_of(&self.screen.frame()).allows_keepalive()
        {
            self.idle.activity(now);
            if self.write_input(liveness::REFRESH).await.is_ok() {
                self.pending_input = Some(PendingInput::Refresh {
                    revision: self.screen.revision(),
                    deadline: Instant::now() + self.timing.response_timeout,
                });
                self.view.keep_alive_sent = self.view.keep_alive_sent.saturating_add(1);
            }
            self.dirty = true;
        } else if self.view.keep_alive_ready && !self.idle.ready(stamp) {
            self.dirty = true;
        }
    }
}
