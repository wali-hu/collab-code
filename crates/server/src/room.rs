//! One open room on this instance: the document, the people and their edits.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use actix_web::web::Bytes;
use collab_core::merge_updates;
use collab_core::{ClientMessage, CloseCode, Frame, Limits, ReceiveError, Received, SyncEngine};
use serde_json::json;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tokio::task::spawn_blocking;
use tokio::time::{Instant, MissedTickBehavior, interval_at, sleep, sleep_until, timeout};
use uuid::Uuid;

use crate::access::Role;
use crate::app::App;
use crate::bus::{Event, Kind, Message};
use crate::document;
use crate::outbox::{Outbox, Outgoing};
use crate::presence::{Person, Presence};
use crate::registry::Command;
use crate::{close, store};

/// Edits are collected this long before they are passed on.
const FLUSH_AFTER: Duration = Duration::from_millis(25);
/// And this long before they are saved, which makes 250 ms with the above.
const SAVE_AFTER: Duration = Duration::from_millis(220);
/// We save edits of another instance ourselves if it has not done so by then.
const UNCONFIRMED: Duration = Duration::from_secs(5);
const UPKEEP: Duration = Duration::from_secs(1);
/// How often everything is checked that a lost message could have changed.
const SAFETY_CHECK: Duration = Duration::from_secs(10);
/// An empty room stays open this long, in case someone only reloads the page.
const LINGER: Duration = Duration::from_secs(1);
const MAX_CURSOR_BYTES: usize = 200;
/// An update without text and without deletions.
const NO_CHANGES: [u8; 2] = [0, 0];

/// Someone who comes in.
pub struct Visitor {
    pub connection: Uuid,
    pub session: String,
    pub role: Role,
    /// Link epoch at the time when the role was checked.
    pub epoch: i32,
    pub person: Person,
    pub outbox: ClosingOutbox,
}

/// Closes the connection when the room ends for any reason, even a crash.
pub struct ClosingOutbox(pub Outbox);

impl Drop for ClosingOutbox {
    fn drop(&mut self) {
        self.0.close(close::RESTARTING);
    }
}

struct Member {
    session: String,
    role: Role,
    epoch: i32,
    outbox: ClosingOutbox,
    /// An edit of this client builds on one that got lost. Nothing is confirmed
    /// until a sync has brought it.
    has_gap: bool,
}

/// The document could not finish some work and is gone.
#[derive(Debug)]
struct EngineLost;

/// Results of work that the room does not wait for.
enum Done {
    /// Whether the room still exists in Postgres.
    Saved(bool),
    Compacted,
    /// The current link epoch, or `None` if the room is deleted.
    Access(Option<i32>),
    EndedSessions(Vec<String>),
}

/// An update that everyone else has to get.
struct Fresh {
    /// `None` if it came from another instance.
    author: Option<Uuid>,
    update: Vec<u8>,
}

/// An edit of another instance that may not be in Postgres yet.
struct Unconfirmed {
    /// Sender and batch, if the sender will tell when it is saved.
    batch: Option<(Uuid, u64)>,
    since: Instant,
    update: Vec<u8>,
}

struct Room {
    app: Arc<App>,
    id: Uuid,
    engine: Option<SyncEngine>,
    members: HashMap<Uuid, Member>,
    presence: Presence,
    done: UnboundedSender<Done>,

    fresh: Vec<Fresh>,
    flush_at: Option<Instant>,

    /// Our clients' edits that are not in Postgres yet.
    unsaved: Vec<Vec<u8>>,
    unconfirmed: Vec<Unconfirmed>,
    /// Number of the last batch that was sent to the other instances.
    batch: u64,
    /// The latest edit of each client that has to be confirmed.
    to_confirm: HashMap<Uuid, u32>,
    save_at: Option<Instant>,
    /// What to tell when the running save has finished.
    saving: Option<Saving>,

    /// Rows in Postgres that a compaction would remove.
    rows: usize,
    is_compacting: bool,
    is_checking_access: bool,
    check_access_again: bool,
    asked_for_repair_at: Option<Instant>,
}

struct Saving {
    batch: u64,
    rows: usize,
    confirm: HashMap<Uuid, u32>,
}

pub async fn run(app: Arc<App>, id: Uuid, mut commands: UnboundedReceiver<Command>) {
    // First subscribe, then load. The other way round would leave a gap.
    let mut events = app.bus.subscribe(id);
    let mut early = Vec::new();
    let connected = async {
        while let Some(event) = events.recv().await {
            match event {
                Event::Connected => return,
                message => early.push(message),
            }
        }
    };
    let _ = timeout(Duration::from_secs(2), connected).await;

    let loaded = tokio::select! {
        loaded = load(&app, id) => loaded,
        () = app.shutdown_begins() => None,
    };
    let Some((engine, rows)) = loaded else {
        app.rooms.close(id, &mut commands, &app.bus);
        return;
    };

    let (done, mut results) = unbounded_channel();
    let mut room = Room {
        app: Arc::clone(&app),
        id,
        engine: Some(engine),
        members: HashMap::new(),
        presence: Presence::default(),
        done,
        fresh: Vec::new(),
        flush_at: None,
        unsaved: Vec::new(),
        unconfirmed: Vec::new(),
        batch: 0,
        to_confirm: HashMap::new(),
        save_at: None,
        saving: None,
        rows,
        is_compacting: false,
        is_checking_access: false,
        check_access_again: false,
        asked_for_repair_at: None,
    };
    let result = async {
        for event in early {
            room.hear(event).await?;
        }
        room.reconnected().await?;
        room.serve(&mut commands, &mut events, &mut results).await
    }
    .await;

    if result.is_err() {
        tracing::error!(room_id = %id, "the room crashed");
    }
    room.end(&mut results).await;
    // Nothing is lost if this room is opened again from here on.
    app.rooms.close(id, &mut commands, &app.bus);
}

async fn load(app: &App, id: Uuid) -> Option<(SyncEngine, usize)> {
    loop {
        match app.store.load(id).await {
            Ok(saved) => {
                let load = move || (document::load(&saved), saved.updates.len());
                return spawn_blocking(load).await.ok();
            }
            Err(error) => {
                tracing::error!(%error, room_id = %id, "cannot load the room");
                sleep(Duration::from_millis(500)).await;
            }
        }
    }
}

impl Room {
    /// Runs until the room is empty, the server stops or the document is lost.
    async fn serve(
        &mut self,
        commands: &mut UnboundedReceiver<Command>,
        events: &mut UnboundedReceiver<Event>,
        results: &mut UnboundedReceiver<Done>,
    ) -> Result<(), EngineLost> {
        let every = |period| {
            let mut interval = interval_at(Instant::now() + period, period);
            interval.set_missed_tick_behavior(MissedTickBehavior::Delay);
            interval
        };
        let mut repair = every(self.app.config.repair_interval);
        let mut upkeep = every(UPKEEP);
        let mut safety_check = every(SAFETY_CHECK);
        let app = Arc::clone(&self.app);
        let mut empty_since = None;
        loop {
            tokio::select! {
                command = commands.recv() => match command {
                    Some(command) => self.obey(command).await?,
                    None => return Ok(()),
                },
                event = events.recv() => match event {
                    Some(event) => self.hear(event).await?,
                    None => return Ok(()),
                },
                Some(done) = results.recv() => self.finish(done),
                () = at(self.flush_at) => self.flush().await?,
                () = at(self.save_at), if self.saving.is_none() => self.save().await?,
                _ = repair.tick() => self.ask_for_repair().await?,
                _ = safety_check.tick() => {
                    let everyone = self.presence.everyone_here();
                    self.publish(Kind::Presence, 0, everyone);
                    self.check_access();
                    self.check_sessions();
                }
                _ = upkeep.tick() => {
                    let now = Instant::now();
                    self.presence.forget_silent_instances(now);
                    if self.presence.has_changed() {
                        self.flush_soon();
                    }
                    if self.unconfirmed.iter().any(|u| now - u.since >= UNCONFIRMED) {
                        self.save_at.get_or_insert(now);
                    }
                    if !self.is_idle() {
                        empty_since = None;
                    } else if now - *empty_since.get_or_insert(now) >= LINGER
                        && self.app.rooms.close_if_empty(self.id, commands, &self.app.bus)
                    {
                        if self.rows > 0 {
                            compact(Arc::clone(&self.app), self.id).await;
                        }
                        return Ok(());
                    }
                }
                () = app.shutdown_begins() => {
                    let message = json!({"t": "restarting", "reconnect_after_ms": 1_000});
                    self.tell_everyone(&Outgoing::text(message.to_string()));
                    return Ok(());
                }
            }
        }
    }

    fn is_idle(&self) -> bool {
        self.members.is_empty()
            && self.fresh.is_empty()
            && self.unsaved.is_empty()
            && self.unconfirmed.is_empty()
            && self.saving.is_none()
            && !self.is_compacting
    }

    /// Closes all connections and saves what is left.
    async fn end(&mut self, results: &mut UnboundedReceiver<Done>) {
        self.members.clear();
        // Works without the document, because merging does not need it.
        if self.flush().await.is_err() {
            tracing::error!(room_id = %self.id, "could not merge the last edits");
        }
        loop {
            if self.saving.is_none() {
                if self.unsaved.is_empty() && self.unconfirmed.is_empty() {
                    return;
                }
                if self.save().await.is_err() {
                    return;
                }
            }
            if let Some(done) = results.recv().await {
                self.finish(done);
            }
        }
    }

    async fn obey(&mut self, command: Command) -> Result<(), EngineLost> {
        match command {
            Command::Join(visitor) => self.enter(*visitor),
            Command::Binary(id, bytes, _permit) => self.receive(id, bytes).await?,
            Command::Text(id, text, _permit) => self.read(id, &text),
            Command::Leave(id) => self.remove(id),
            Command::LinksReset(epoch) => self.links_reset(epoch),
            Command::RoomDeleted => self.room_deleted(),
        }
        Ok(())
    }

    fn enter(&mut self, visitor: Visitor) {
        let id = visitor.connection;
        self.presence.enter(visitor.person);
        self.flush_soon();
        let outbox = &visitor.outbox.0;
        outbox.send(Outgoing::text(self.presence.for_new_client()));
        if visitor.role.can_edit()
            && let Some(engine) = &self.engine
        {
            let state_vector = engine.state_vector();
            let request = Frame::SyncRequest { state_vector };
            outbox.send(Outgoing::Binary(request.encode().into()));
        }
        let member = Member {
            session: visitor.session,
            role: visitor.role,
            epoch: visitor.epoch,
            outbox: visitor.outbox,
            has_gap: false,
        };
        self.members.insert(id, member);
        // The links may have been reset while this visitor was on the way in.
        self.check_access();
    }

    fn remove(&mut self, id: Uuid) {
        if self.members.remove(&id).is_some() {
            self.to_confirm.remove(&id);
            self.presence.leave(id);
            self.flush_soon();
        }
    }

    fn expel(&mut self, id: Uuid, code: u16) {
        if let Some(member) = self.members.get(&id) {
            member.outbox.0.close(code);
            self.remove(id);
        }
    }

    fn expel_all(&mut self, code: u16, is_affected: impl Fn(&Member) -> bool) {
        let affected = self.members.iter().filter(|(_, m)| is_affected(m));
        let affected: Vec<_> = affected.map(|(id, _)| *id).collect();
        for id in affected {
            self.expel(id, code);
        }
    }

    fn links_reset(&mut self, epoch: u64) {
        self.expel_all(close::NOT_ALLOWED, |member| {
            member.role != Role::Owner && u64::from(member.epoch.unsigned_abs()) < epoch
        });
    }

    fn room_deleted(&mut self) {
        self.expel_all(close::ROOM_DELETED, |_| true);
    }

    fn tell_everyone(&self, message: &Outgoing) {
        for member in self.members.values() {
            member.outbox.0.send(message.clone());
        }
    }

    fn publish(&self, kind: Kind, number: u64, payload: Vec<u8>) {
        self.app.bus.publish(self.id, kind, number, payload);
    }

    fn flush_soon(&mut self) {
        self.flush_at
            .get_or_insert_with(|| Instant::now() + FLUSH_AFTER);
    }

    /// Runs `work` where it cannot block other rooms or sockets.
    async fn with_engine<T: Send + 'static>(
        &mut self,
        work: impl FnOnce(&mut SyncEngine) -> T + Send + 'static,
    ) -> Result<T, EngineLost> {
        let mut engine = self.engine.take().ok_or(EngineLost)?;
        let work = spawn_blocking(move || {
            let result = work(&mut engine);
            (engine, result)
        });
        let (engine, result) = work.await.map_err(|_| EngineLost)?;
        self.engine = Some(engine);
        Ok(result)
    }

    fn read(&mut self, id: Uuid, text: &str) {
        if !self.members.contains_key(&id) {
            return;
        }
        match ClientMessage::parse(text) {
            Ok(ClientMessage::Cursor { anchor, head })
                if anchor.len() <= MAX_CURSOR_BYTES && head.len() <= MAX_CURSOR_BYTES =>
            {
                self.presence.move_cursor(id, anchor, head);
                self.flush_soon();
            }
            _ => self.expel(id, CloseCode::Malformed as u16),
        }
    }

    /// Handles a frame from one of our clients.
    async fn receive(&mut self, id: Uuid, bytes: Bytes) -> Result<(), EngineLost> {
        let Some(member) = self.members.get(&id) else {
            return Ok(());
        };
        let (edit, is_sync) = match Frame::decode(&bytes, Limits::default().max_frame_bytes) {
            Ok(Frame::SyncRequest { .. }) => (None, false),
            Ok(Frame::Update { seq, update }) => (Some((seq, update == NO_CHANGES)), false),
            Ok(Frame::SyncReply { seq, update }) => (Some((seq, update == NO_CHANGES)), true),
            Ok(Frame::Ack { .. }) => {
                self.expel(id, CloseCode::Malformed as u16);
                return Ok(());
            }
            Err(error) => {
                self.expel(id, error.close_code() as u16);
                return Ok(());
            }
        };
        if edit.is_some() && !member.role.can_edit() {
            self.expel(id, close::NOT_ALLOWED);
            return Ok(());
        }

        let session = member.session.clone();
        match self.process(&session, bytes, edit.is_some()).await? {
            Err(code) => self.expel(id, code as u16),
            Ok(received) => self.accept(id, received, edit, is_sync),
        }
        Ok(())
    }

    /// Lets the document handle a frame, within the limits of the session.
    async fn process(
        &mut self,
        session: &str,
        bytes: Bytes,
        is_edit: bool,
    ) -> Result<Result<Received, CloseCode>, EngineLost> {
        let app = Arc::clone(&self.app);
        let frame = bytes.clone();
        let mut new_authors = 0;
        if is_edit {
            let count = move |engine: &mut SyncEngine| engine.new_authors_in(&frame);
            let Some(count) = self.within_budget(session, |_| count).await? else {
                return Ok(Err(CloseCode::TooMuchWork));
            };
            new_authors = count as i64;
        }
        if new_authors > 0 && !app.authors.take(self.id, session, new_authors).await {
            return Ok(Err(CloseCode::DocumentTooLarge));
        }

        let receive = |millis| {
            move |engine: &mut SyncEngine| match millis {
                0 => Err(ReceiveError::OutOfTime),
                _ => engine.receive_within(&bytes, millis),
            }
        };
        let result = self.within_budget(session, receive).await?;
        let result = result.unwrap_or(Err(ReceiveError::OutOfTime));
        if matches!(result, Err(ReceiveError::OutOfTime)) {
            // Trying again must not cost anything (R36).
            app.work.spend(self.id, session, Duration::MAX);
        }
        let was_used = matches!(&result, Ok(received) if !received.applied.is_empty());
        if new_authors > 0 && !was_used {
            app.authors.give_back(self.id, session, new_authors).await;
        }
        Ok(result.map_err(|error| error.close_code()))
    }

    /// Runs work on the document and takes its time from the session's budget.
    /// `prepare` gets the milliseconds that are left. Returns `None` if there
    /// are none.
    async fn within_budget<T: Send + 'static, W>(
        &mut self,
        session: &str,
        prepare: impl FnOnce(u64) -> W,
    ) -> Result<Option<T>, EngineLost>
    where
        W: FnOnce(&mut SyncEngine) -> T + Send + 'static,
    {
        let left = self.app.work.left(self.id, session).as_millis() as u64;
        if left == 0 {
            return Ok(None);
        }
        let work = prepare(left);
        let (result, spent) = self
            .with_engine(move |engine| document::measure(|| work(engine)))
            .await?;
        self.app.work.spend(self.id, session, spent);
        Ok(Some(result))
    }

    /// `edit` is the number of the edit, and whether it is empty.
    fn accept(&mut self, id: Uuid, received: Received, edit: Option<(u32, bool)>, is_sync: bool) {
        let Some(member) = self.members.get_mut(&id) else {
            return;
        };
        if let Some(reply) = received.reply {
            member.outbox.0.send(Outgoing::Binary(reply.into()));
        }
        let Some((seq, is_empty)) = edit else {
            return;
        };
        if received.waiting {
            member.has_gap = true;
        } else if is_sync {
            member.has_gap = false;
        }
        if !member.has_gap {
            // An ACK also covers all earlier edits. An edit that is not new can
            // still be unsaved, if it came through another connection.
            let saving = self.saving.as_ref();
            let is_waiting = self.to_confirm.contains_key(&id)
                || saving.is_some_and(|saving| saving.confirm.contains_key(&id));
            if is_empty && !is_waiting {
                self.confirm(&HashMap::from([(id, seq)]));
            } else {
                self.to_confirm.insert(id, seq);
                self.save_soon();
            }
        }
        self.pass_on(received.applied, Some(id));
    }

    fn pass_on(&mut self, updates: Vec<Vec<u8>>, author: Option<Uuid>) {
        if updates.is_empty() {
            return;
        }
        let fresh = updates.into_iter().map(|update| Fresh { author, update });
        self.fresh.extend(fresh);
        self.flush_soon();
    }

    /// Sends what is new to our clients and to the other instances.
    async fn flush(&mut self) -> Result<(), EngineLost> {
        self.flush_at = None;
        if self.presence.has_changed() {
            let news = self.presence.flush();
            if let Some(text) = news.for_clients {
                self.tell_everyone(&Outgoing::text(text));
            }
            if let Some(payload) = news.for_instances {
                self.publish(Kind::PresenceChange, 0, payload);
            }
        }

        let fresh = std::mem::take(&mut self.fresh);
        if fresh.is_empty() {
            return Ok(());
        }
        let authors: HashSet<_> = fresh.iter().map(|fresh| fresh.author).collect();
        let merge = move || {
            let ours = fresh.iter().filter(|fresh| fresh.author.is_some());
            let ours = merge_updates(ours.map(|fresh| fresh.update.clone()).collect());
            let all = if fresh.iter().all(|fresh| fresh.author.is_some()) {
                ours.clone()
            } else {
                merge_updates(fresh.into_iter().map(|fresh| fresh.update).collect())
            };
            let frame = |update| Frame::Update { seq: 0, update }.encode().into();
            let all: Vec<Bytes> = all.into_iter().map(frame).collect();
            (ours, all)
        };
        let (ours, all) = spawn_blocking(merge).await.map_err(|_| EngineLost)?;
        for (id, member) in &self.members {
            // Someone who made all of these edits has them already.
            if authors.len() == 1 && authors.contains(&Some(*id)) {
                continue;
            }
            for frame in &all {
                member.outbox.0.send(Outgoing::Binary(frame.clone()));
            }
        }
        if !ours.is_empty() {
            self.batch += 1;
            for update in &ours {
                self.publish(Kind::Update, self.batch, update.clone());
            }
            self.unsaved.extend(ours);
            self.save_soon();
        }
        Ok(())
    }

    fn save_soon(&mut self) {
        self.save_at
            .get_or_insert_with(|| Instant::now() + SAVE_AFTER);
    }

    /// Starts saving everything that is not in Postgres. Clients get their
    /// confirmation after that.
    async fn save(&mut self) -> Result<(), EngineLost> {
        self.flush().await?;
        self.save_at = None;
        // Our clients' edits can build on edits of other instances. If such an
        // instance crashes before it has saved them, ours would be useless.
        let others = std::mem::take(&mut self.unconfirmed);
        let mut updates: Vec<_> = others.into_iter().map(|other| other.update).collect();
        updates.append(&mut self.unsaved);
        let confirm = std::mem::take(&mut self.to_confirm);
        if updates.is_empty() {
            self.confirm(&confirm);
            return Ok(());
        }
        let merge = move || merge_updates(updates);
        let updates = spawn_blocking(merge).await.map_err(|_| EngineLost)?;
        self.saving = Some(Saving {
            batch: self.batch,
            rows: updates.len(),
            confirm,
        });
        let (store, id, done) = (self.app.store.clone(), self.id, self.done.clone());
        tokio::spawn(async move {
            let _ = done.send(Done::Saved(save_updates(&store, id, &updates).await));
        });
        Ok(())
    }

    fn confirm(&self, edits: &HashMap<Uuid, u32>) {
        for (id, seq) in edits {
            if let Some(member) = self.members.get(id) {
                let ack = Frame::Ack { seq: *seq };
                member.outbox.0.send(Outgoing::Binary(ack.encode().into()));
            }
        }
    }

    fn finish(&mut self, done: Done) {
        match done {
            Done::Saved(room_exists) => {
                let Some(saving) = self.saving.take() else {
                    return;
                };
                if !room_exists {
                    self.room_deleted();
                    return;
                }
                self.confirm(&saving.confirm);
                self.publish(Kind::Saved, saving.batch, Vec::new());
                self.rows += saving.rows;
                if self.rows >= self.app.config.compact_after_updates && !self.is_compacting {
                    self.is_compacting = true;
                    self.rows = 0;
                    let (app, id, done) = (Arc::clone(&self.app), self.id, self.done.clone());
                    tokio::spawn(async move {
                        compact(app, id).await;
                        let _ = done.send(Done::Compacted);
                    });
                }
            }
            Done::Compacted => self.is_compacting = false,
            Done::Access(epoch) => {
                self.is_checking_access = false;
                match epoch {
                    Some(epoch) => self.links_reset(epoch.unsigned_abs().into()),
                    None => self.room_deleted(),
                }
                if std::mem::take(&mut self.check_access_again) {
                    self.check_access();
                }
            }
            Done::EndedSessions(ended) => {
                self.expel_all(close::SESSION_ENDED, |m| ended.contains(&m.session));
            }
        }
    }

    /// Looks up in Postgres who still has access. Control messages from other
    /// instances can get lost.
    fn check_access(&mut self) {
        if self.members.is_empty() {
            return;
        }
        if self.is_checking_access {
            self.check_access_again = true;
            return;
        }
        self.is_checking_access = true;
        let (store, id, done) = (self.app.store.clone(), self.id, self.done.clone());
        tokio::spawn(async move {
            loop {
                if let Ok(room) = store.room(id).await {
                    let _ = done.send(Done::Access(room.map(|room| room.link_epoch)));
                    return;
                }
                if done.is_closed() {
                    return;
                }
                sleep(Duration::from_secs(1)).await;
            }
        });
    }

    fn check_sessions(&self) {
        let sessions: HashSet<_> = self.members.values().map(|m| m.session.clone()).collect();
        if sessions.is_empty() {
            return;
        }
        let (app, done) = (Arc::clone(&self.app), self.done.clone());
        tokio::spawn(async move {
            // Without an answer, everyone can stay.
            if let Ok(ended) = app.sessions.ended(sessions.into_iter().collect()).await
                && !ended.is_empty()
            {
                let _ = done.send(Done::EndedSessions(ended));
            }
        });
    }

    async fn hear(&mut self, event: Event) -> Result<(), EngineLost> {
        match event {
            Event::Connected => self.reconnected().await,
            Event::Message(message) => self.hear_message(message).await,
        }
    }

    /// Messages in both directions may have been lost until now.
    async fn reconnected(&mut self) -> Result<(), EngineLost> {
        self.publish(Kind::PresenceRequest, 0, Vec::new());
        let everyone = self.presence.everyone_here();
        self.publish(Kind::Presence, 0, everyone);
        self.check_access();
        self.ask_for_repair().await
    }

    async fn ask_for_repair(&mut self) -> Result<(), EngineLost> {
        self.asked_for_repair_at = Some(Instant::now());
        let request = self.with_engine(|engine| engine.repair_request()).await?;
        self.publish(Kind::RepairRequest, 0, request);
        Ok(())
    }

    async fn hear_message(&mut self, message: Message) -> Result<(), EngineLost> {
        let now = Instant::now();
        let (from, number, payload) = (message.from, message.number, message.payload);
        match message.kind {
            Kind::Update => return self.hear_update(from, number, payload).await,
            Kind::Saved => self
                .unconfirmed
                .retain(|u| !matches!(u.batch, Some((sender, n)) if sender == from && n <= number)),
            Kind::RepairRequest => {
                let answer = move |engine: &mut SyncEngine| engine.repair_answer(&payload);
                if let Some(update) = self.with_engine(answer).await? {
                    // Without a number, because it can contain unsaved edits.
                    self.publish(Kind::Update, 0, update);
                }
            }
            Kind::PresenceRequest => {
                let everyone = self.presence.everyone_here();
                self.publish(Kind::Presence, 0, everyone);
            }
            Kind::Presence => {
                self.presence.replace_instance(from, &payload, now);
            }
            Kind::PresenceChange => {
                if self.presence.change_instance(from, &payload, now) {
                    self.publish(Kind::PresenceRequest, 0, Vec::new());
                }
            }
            Kind::LinksReset => self.links_reset(number),
            Kind::RoomDeleted => self.room_deleted(),
        }
        if self.presence.has_changed() {
            self.flush_soon();
        }
        Ok(())
    }

    /// Another instance has accepted this edit, so we do as well.
    async fn hear_update(
        &mut self,
        from: Uuid,
        number: u64,
        update: Vec<u8>,
    ) -> Result<(), EngineLost> {
        let apply = move |engine: &mut SyncEngine| {
            let received = engine.apply_accepted(&update);
            (received, update)
        };
        let (received, update) = self.with_engine(apply).await?;
        let received = match received {
            Ok(received) => received,
            Err(error) => {
                tracing::error!(%error, room_id = %self.id, "an instance sent a bad update");
                return Ok(());
            }
        };
        let since = Instant::now();
        // It can also complete edits that arrived earlier. The sender cannot
        // tell whether those are saved.
        let is_alone = received.applied.len() == 1 && received.applied[0] == update;
        let batch = (number > 0 && is_alone).then_some((from, number));
        let unconfirmed = received.applied.iter().map(|update| Unconfirmed {
            batch,
            since,
            update: update.clone(),
        });
        self.unconfirmed.extend(unconfirmed);
        self.pass_on(received.applied, None);

        // Something was lost. Do not wait for the next regular repair.
        let asked = self.asked_for_repair_at;
        if received.waiting && asked.is_none_or(|at| since - at >= UPKEEP) {
            self.ask_for_repair().await?;
        }
        Ok(())
    }
}

async fn at(time: Option<Instant>) {
    match time {
        Some(time) => sleep_until(time).await,
        None => std::future::pending().await,
    }
}

/// Tries until it works. Returns false if the room does not exist anymore.
async fn save_updates(store: &store::Store, room: Uuid, updates: &[Vec<u8>]) -> bool {
    let mut pause = Duration::from_millis(100);
    loop {
        // An attempt that failed may still have been saved. A second copy of an
        // update changes nothing.
        match timeout(Duration::from_secs(10), store.append(room, updates)).await {
            Ok(Ok(room_exists)) => return room_exists,
            Ok(Err(error)) => tracing::error!(%error, room_id = %room, "cannot save edits"),
            Err(_) => tracing::error!(room_id = %room, "saving edits takes too long"),
        }
        sleep(pause).await;
        pause = (2 * pause).min(Duration::from_secs(2));
    }
}

async fn compact(app: Arc<App>, room: Uuid) {
    let merge = |saved| async {
        let result = spawn_blocking(move || document::compact(&saved)).await;
        result.ok().flatten()
    };
    if let Err(error) = app.store.compact(room, merge).await {
        // Everything is still there, and the next compaction tries again.
        tracing::error!(%error, room_id = %room, "cannot compact the room");
    }
}
