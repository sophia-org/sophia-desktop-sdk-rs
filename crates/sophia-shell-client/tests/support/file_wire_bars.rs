//! The example panel `sophia-bars-rs` against a scripted Session, as the first
//! guest trial uses it.
use super::*;
use std::cell::RefCell;

#[path = "../../../../examples/sophia-bars-rs/src/bars.rs"]
#[allow(dead_code)]
mod program;

thread_local!(static LINES: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) });

fn said() -> Vec<String> {
    LINES.with(|lines| lines.take())
}

struct Held {
    sent: Sent,
    id: u64,
    source: u64,
}

struct Session {
    bars: program::Bars,
    peer: Peer,
    files: Vec<File>,
    held: Vec<Held>,
    allocations: u64,
    /// This source gets its `SP1Q` and no more.
    stuck: Option<u32>,
    waiting: Vec<Offer>,
    /// Scenes get no outcome while this is set.
    slow: bool,
    scenes: Vec<BoundCommit>,
    answers: Vec<ContentActionAck>,
    epoch: u64,
}

impl Session {
    fn start(pointer: bool) -> Self {
        let (mut connection, mut peer) = if pointer {
            open_pointer()
        } else {
            open_shared()
        };
        peer.hold_pixel_offers = true;
        let (sources, files) = (0..3).map(|_| ExclusivePanel::for_tests().unwrap()).unzip();
        connection.give_pixel_sources(sources).unwrap();
        serve(&mut peer, "outputs", 0x501, "outputs-5");
        say(&mut peer, "say-outputs-5");
        serve(&mut peer, NODE, 0x902, "bindings-2");
        announcement(&mut peer, OUTPUT_BINDINGS, 5, 0x902);
        said();
        let log = |line: &str| LINES.with(|lines| lines.borrow_mut().push(line.into()));
        let mut session = Self {
            bars: program::Bars::new(connection, log),
            peer,
            files,
            held: vec![],
            allocations: 20,
            stuck: None,
            waiting: vec![],
            slow: false,
            scenes: vec![],
            answers: vec![],
            epoch: 0,
        };
        session.run();
        assert_eq!(said(), ["r22 ready 1 1 1", "r22 ready 2 2 2"]);
        session
    }

    fn run(&mut self) {
        for _ in 0..80 {
            assert!(self.bars.step().unwrap());
            self.peer.pump();
            while let Some(held) = self.peer.pixel_offers.pop_front() {
                let offer = Offer::decode(&held.data).unwrap();
                self.peer.answer_write(held.tag, 128);
                self.pixel(b"SP1Q", &offer);
                if self.stuck == Some(self.source(&offer)) {
                    self.waiting.push(offer);
                } else {
                    self.copied(&offer);
                }
            }
            while let Some(held) = self.peer.submits.pop_front() {
                let (submission, kind) = staged(&self.peer, &held);
                let size = SHELL_FILE_SUBMIT_BYTES as u32;
                self.peer.answer_write(held.tag, size);
                let event = self.peer.submitted(submission, kind);
                self.peer.push(event);
                let record = self.peer.transactions.last().unwrap().clone();
                self.takes(kind, &record);
            }
        }
    }

    fn source(&self, offer: &Offer) -> u32 {
        let held = self.held.iter().find(|held| held.id == offer.allocation.id);
        held.unwrap().source as u32
    }

    fn header(&mut self, kind: ShellFileKind) -> ShellFileHeader {
        ShellFileHeader {
            kind,
            connection_epoch: EPOCH,
            submission_id: 0,
            sequence: self.peer.take_sequence(),
        }
    }

    fn pixel(&mut self, magic: &[u8; 4], offer: &Offer) {
        let size = offer.width as u64 | (offer.height as u64) << 32;
        let whole = offer.width as u64 * offer.height as u64 * 4;
        let tail = if magic == b"SP1Q" {
            [0, size, whole, 0]
        } else {
            [0; 4]
        };
        let ids = [EPOCH, 3, 3, self.peer.take_sequence(), offer.number];
        let resource = [offer.resource.id, offer.resource.generation];
        let words = ids.into_iter().chain(resource).chain(tail);
        let mut event = [&magic[..], &96_u32.to_le_bytes()].concat();
        event.extend(words.flat_map(u64::to_le_bytes));
        self.peer.push(event);
    }

    /// Checks every pixel of the copy and gives the source back.
    fn copied(&mut self, offer: &Offer) {
        let whole = offer.width as usize * offer.height as usize * 4;
        let mut pixels = vec![0; whole];
        let file = &self.files[self.source(offer) as usize - 1];
        file.read_exact_at(&mut pixels, 0).unwrap();
        assert!(pixels.chunks(4).all(|pixel| pixel[3] == 255));
        let status = ContentResourceStatus {
            grant: GRANT,
            resource: offer.resource,
            status: 2,
            reason: 0,
            next_ordinal: 0,
            admitted_bytes: whole as u64,
        };
        let header = self.header(ShellFileKind::ResourceStatus);
        let record = ShellFileTransactionRecord {
            transaction: tx(offer.number),
            record: ShellContentRecord::ResourceStatus(status),
        };
        let event = encode_shell_file_resource_status(header, &record).unwrap();
        self.peer.push(event);
        self.pixel(b"SP1R", offer);
    }

    fn released(&mut self, resource: ContentResourceId) {
        let header = self.header(ShellFileKind::ResourceReleased);
        let record = ShellFileTransactionRecord {
            transaction: tx(900),
            record: ShellContentRecord::ResourceReleased(ContentResourceReleased {
                grant: GRANT,
                resource,
                reason: 0,
            }),
        };
        let event = encode_shell_file_resource_released(header, &record).unwrap();
        self.peer.push(event);
    }

    fn discover(&mut self) {
        let row = |held: &Held| {
            let (request, _, binding) = &held.sent;
            [
                held.id,
                1,
                request.output.id,
                request.output.generation,
                request.desired_width.into(),
                request.desired_height.into(),
                *binding,
                held.source | u64::from(request.role) << 32,
            ]
        };
        self.held
            .sort_by_key(|held| (held.source, held.sent.0.role));
        let rows: Vec<_> = self.held.iter().map(row).collect();
        self.peer.discovery = targets([EPOCH, 3, 3], &rows);
    }

    fn takes(&mut self, kind: ShellFileKind, record: &[u8]) {
        match kind {
            ShellFileKind::AllocationRequest => {
                let record = allocation::decode_request(record).unwrap();
                let ShellContentRecord::AllocationRequest(request) = record.value.record else {
                    panic!()
                };
                let sent = (request, record.value.transaction, record.binding_generation);
                if sent.0.operation == 3 {
                    let at = self.held.iter().position(|held| held.id == sent.0.prior.id);
                    // Refused if the allocation is already over.
                    let status = if at.is_some() { 3 } else { 2 };
                    let id = at.map_or((0, 0), |at| (self.held.remove(at).id, 1));
                    self.discover();
                    let reason = if at.is_some() { 0 } else { 8 };
                    return result(&mut self.peer, &sent, status, reason, id);
                }
                self.allocations += 1;
                let (id, source) = (self.allocations, sent.0.output.id);
                result(&mut self.peer, &sent, 1, 0, (id, 1));
                self.held.push(Held { sent, id, source });
                self.discover();
            }
            ShellFileKind::FrameStreamOpen => {
                let bound = frame::decode(record, ShellFileClass::Candidate).unwrap();
                let ShellFrameRecord::Open { transaction, key } = bound.record else {
                    panic!()
                };
                let record = ShellFrameRecord::Opened {
                    transaction,
                    key,
                    ttl_millis: 100,
                };
                let header = self.header(ShellFileKind::FrameStreamOpened);
                let event = BoundFrame { record, ..bound };
                self.peer.push(frame::encode(header, &event).unwrap());
            }
            ShellFileKind::FrameCommit => {
                let commit = frame::decode_commit(&shared_limits(false).base, record).unwrap();
                self.scenes.push(commit);
                if !self.slow {
                    self.outcome(2, 0);
                }
            }
            ShellFileKind::ResourceRetire => {
                let value = decode_shell_file_resource_retire(record).unwrap();
                let ShellContentRecord::ResourceRetire(retire) = value.record else {
                    panic!()
                };
                self.released(retire.resource);
            }
            ShellFileKind::ActionAck => self.answers.push(input::answer_in(record).1),
            kind => panic!("{kind:?}"),
        }
    }

    /// Of the last scene.
    fn outcome(&mut self, kind: u16, reason: u16) {
        let commit = self.scenes.last().unwrap().clone();
        let candidate = &commit.commit.candidate;
        self.epoch += 1;
        let presented = u64::from(kind == 2);
        let record = ShellFrameRecord::Outcome {
            transaction: commit.commit.transaction,
            outcome: ContentCandidateOutcome {
                grant: GRANT,
                candidate_generation: candidate.candidate_generation,
                output: candidate.output,
                kind,
                reason,
                presentation_epoch: self.epoch * presented,
                work_area_generation: 0,
                wm_commit_generation: 0,
            },
            stream_id: candidate.pacing_permit,
            allocation: candidate.surfaces[0].allocation,
            facts_generation: 0,
            credit_expires_msec: 9,
        };
        let header = self.header(ShellFileKind::FrameOutcome);
        let event = BoundFrame {
            record,
            binding_generation: commit.binding_generation,
        };
        self.peer.push(frame::encode(header, &event).unwrap());
        if let Some(retire) = commit.commit.retire.filter(|_| kind == 2) {
            self.released(retire.resource);
        }
    }

    /// A click on a target of the last scene of this output, or a dismissal.
    fn press(&mut self, event_id: u64, output: u64, target: u64) {
        let of = |scene: &&BoundCommit| scene.commit.candidate.output.id == output;
        let scene = self.scenes.iter().rev().find(of).unwrap();
        let surface = if target == 0 { 1 } else { 0 };
        let candidate = &scene.commit.candidate;
        let action = ContentAction {
            grant: GRANT,
            output: candidate.output,
            candidate_generation: candidate.candidate_generation,
            presentation_epoch: self.epoch,
            interaction_generation: 1,
            allocation: candidate.surfaces[surface].allocation,
            target_id: target,
            target_generation: target.min(1),
            action_id: target,
            event_id,
            kind: if target == 0 { 2 } else { 1 },
            reason: 0,
        };
        let header = self.header(ShellFileKind::Action);
        let record = ShellFileTransactionRecord {
            transaction: tx(3),
            record: ShellContentRecord::Action(action),
        };
        let event = encode_shell_file_transaction(header, &record).unwrap();
        self.peer.push(event);
    }

    /// The output and the number of surfaces of each scene after the first ones.
    fn new_scenes(&self, from: usize) -> Vec<(u64, usize)> {
        let of = |scene: &BoundCommit| {
            let candidate = &scene.commit.candidate;
            (candidate.output.id, candidate.surfaces.len())
        };
        self.scenes[from..].iter().map(of).collect()
    }
}

#[test]
fn the_fixed_trial_runs_to_its_end() {
    for pointer in [false, true] {
        let mut session = Session::start(pointer);
        assert_eq!(session.new_scenes(0), [(1, 1), (2, 1)]);
        let [left, right] = &session.scenes[0].targets[..] else {
            panic!()
        };
        assert_eq!((left.0.bounds_px.x, left.0.bounds_px.width), (0, 960));
        assert_eq!((right.0.bounds_px.x, right.0.bounds_px.width), (960, 960));
        // One click is one repaint of that bar.
        session.press(1, 1, 1);
        session.run();
        assert_eq!(said(), ["r22 action 1 1"]);
        assert_eq!(session.new_scenes(2), [(1, 1)]);
        // Session holds the source of the first bar. The second goes on twice.
        session.stuck = Some(1);
        session.press(2, 1, 1);
        session.run();
        session.press(3, 2, 1);
        session.press(4, 2, 1);
        session.run();
        assert_eq!(session.new_scenes(3), [(2, 1), (2, 1)]);
        assert_eq!(session.answers.len(), 4);
        session.stuck = None;
        let offer = session.waiting.pop().unwrap();
        session.copied(&offer);
        session.run();
        assert_eq!(session.new_scenes(5), [(1, 1)]);
        let lines = ["r22 action 1 1", "r22 action 2 1", "r22 action 2 1"];
        assert_eq!(said(), lines);
        // A popout, and a press outside.
        session.press(5, 1, 2);
        session.run();
        assert_eq!(said(), ["r22 action 1 2", "r22 popout 1"]);
        assert_eq!(session.new_scenes(6), [(1, 2)]);
        let request = &session.held[1].sent.0;
        assert_eq!((request.desired_width, request.desired_height), (200, 120));
        session.press(6, 1, 0);
        session.run();
        assert_eq!(said(), ["r22 dismiss 1"]);
        assert_eq!(session.new_scenes(7), [(1, 1)]);
        assert_eq!(session.held.len(), 2);
        // Nothing is drawn by itself, and the popout opens again.
        session.run();
        assert_eq!(session.new_scenes(8), []);
        session.press(7, 2, 2);
        session.run();
        assert_eq!(said(), ["r22 action 2 2", "r22 popout 2"]);
        assert!(session.answers.iter().all(|answer| answer.disposition == 1));
    }
}

/// Session refuses the repaint, because its scene still shows the popout.
#[test]
fn a_dismissal_crosses_a_repaint() {
    let mut session = Session::start(false);
    session.press(1, 1, 2);
    session.run();
    session.slow = true;
    session.press(2, 1, 1);
    session.run();
    session.press(3, 1, 0);
    let before = session.scenes.len();
    session.outcome(3, 11);
    session.slow = false;
    session.run();
    // The popout goes, and then the one repaint is shown.
    assert_eq!(session.new_scenes(before), [(1, 1), (1, 1)]);
    // A wish during the closing is kept, and Session ends the popout itself.
    session.press(4, 1, 2);
    session.run();
    session.slow = true;
    session.press(5, 1, 0);
    session.run();
    session.press(6, 2, 2);
    session.run();
    let at = session.held.iter().position(|held| held.sent.0.role == 2);
    let popout = session.held.remove(at.unwrap());
    session.slow = false;
    session.outcome(2, 0);
    result(&mut session.peer, &popout.sent, 4, 8, (popout.id, 1));
    session.discover();
    session.run();
    assert_eq!(said().last().unwrap(), "r22 popout 2");
}

#[test]
fn a_scene_that_is_refused_without_a_popout_ends_the_program() {
    let mut session = Session::start(false);
    session.slow = true;
    session.press(1, 1, 1);
    session.run();
    session.outcome(3, 11);
    session.peer.pump();
    let error = (0..80).find_map(|_| {
        session.peer.pump();
        session.bars.step().err()
    });
    let text = error.unwrap().to_string();
    assert_eq!(text, "binding 1: a scene was refused, reason 11");
}
