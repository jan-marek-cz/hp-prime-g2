//! The command loop against [`FakeChip`] and a link that plays the computer.

use std::collections::VecDeque;
use std::ops::Range;
use std::pin::pin;
use std::task::{Context, Poll, Waker};

use super::*;
use crate::fake::{ERASE_BUSY, FakeChip, G2_BAD, Op, PROGRAM_BUSY};
use crate::{RESULT_FCB, RESULT_UNREADABLE, VERSION, crc32};

/// Polls until done, or until it waits for more than the test sends: the
/// fakes never wait otherwise.
fn block_on<F: Future>(future: F) -> Option<F::Output> {
    let mut future = pin!(future);
    let mut context = Context::from_waker(Waker::noop());
    match future.as_mut().poll(&mut context) {
        Poll::Ready(output) => Some(output),
        Poll::Pending => None,
    }
}

/// What the link was asked to do, in order.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Io {
    Receive(Wait),
    ReceiveBlock,
    Send(usize, Wait),
}

type Transfer = Result<Vec<u8>, LinkError>;

struct FakeLink {
    incoming: VecDeque<Transfer>,
    sent: Vec<Vec<u8>>,
    io: Vec<Io>,
    /// Fail the send with this number (0-based) with Reset.
    fail_send: Option<usize>,
    sends: usize,
}

impl FakeLink {
    /// The next transfer; once the test sends no more, serve waits for ever.
    async fn next(&mut self, buf: &mut [u8]) -> Result<usize, LinkError> {
        let Some(data) = self.incoming.pop_front() else {
            return core::future::pending().await;
        };
        let data = data?;
        let n = data.len().min(buf.len());
        buf[..n].copy_from_slice(&data[..n]);
        Ok(n)
    }
}

impl Link for FakeLink {
    async fn receive(&mut self, buf: &mut [u8], wait: Wait) -> Result<usize, LinkError> {
        self.io.push(Io::Receive(wait));
        self.next(buf).await
    }

    async fn receive_block(&mut self, buf: &mut [u8]) -> Result<usize, LinkError> {
        self.io.push(Io::ReceiveBlock);
        self.next(buf).await
    }

    async fn send(&mut self, data: &[u8], wait: Wait) -> Result<(), LinkError> {
        let n = self.sends;
        self.sends += 1;
        if self.fail_send == Some(n) {
            return Err(LinkError::Reset);
        }
        self.io.push(Io::Send(data.len(), wait));
        self.sent.push(data.to_vec());
        Ok(())
    }
}

#[derive(Default)]
struct Events(Vec<Event>);

impl Ui for Events {
    fn event(&mut self, event: Event) {
        self.0.push(event);
    }
}

const UID: u64 = 0x0123_4567_89AB_CDEF;

/// What the helper finds on the G2: WP# works (status 0x60).
fn info() -> Info {
    Info {
        version: VERSION,
        nand_id: [0xad, 0xdc, 0x90, 0x95, 0x56, 0, 0, 0],
        geometry: Geometry::from_id(&[0xad, 0xdc, 0x90, 0x95]).unwrap(),
        nand_status: 0x60,
        ocotp_cfg0: 0x89AB_CDEF,
        ocotp_cfg1: 0x0123_4567,
        ..Info::default()
    }
}

struct Setup {
    chip: FakeChip,
    info: Info,
    fail_send: Option<usize>,
    /// The page buffer's size, if not one page.
    page: Option<usize>,
}

struct Run {
    /// `None`: serve waits for the next command.
    finish: Option<Finish>,
    link: FakeLink,
    chip: FakeChip,
    events: Vec<Event>,
    erases: Vec<u8>,
    unfinished: Vec<bool>,
}

impl Setup {
    fn new(chip: FakeChip) -> Setup {
        Setup {
            chip,
            info: info(),
            fail_send: None,
            page: None,
        }
    }

    /// Runs `serve` until the last of `incoming`, a restart, ends it. The
    /// chip must have seen nothing it must not see.
    fn run(self, incoming: Vec<Transfer>) -> Run {
        let run = self.run_all(incoming);
        assert_eq!(run.finish, Some(Finish::Restart), "serve did not restart");
        run
    }

    /// Like [`Setup::run`], but the helper refuses the restart at the end:
    /// the flash may hold a half-done change (rule 13). Then it waits for
    /// the next command.
    fn run_unfinished(self, incoming: Vec<Transfer>) -> Run {
        let run = self.run_all(incoming);
        assert_eq!(run.finish, None, "serve restarted");
        assert_eq!(run.headers().last(), Some(&Status::Unfinished));
        run
    }

    /// Runs `serve` on all of `incoming`.
    fn run_all(self, incoming: Vec<Transfer>) -> Run {
        let Setup {
            mut chip,
            info,
            fail_send,
            page,
        } = self;
        let mut link = FakeLink {
            incoming: incoming.into(),
            sent: Vec::new(),
            io: Vec::new(),
            fail_send,
            sends: 0,
        };
        let mut ui = Events::default();
        let geometry = info.geometry;
        let mut block = vec![0u8; geometry.chunk()];
        let mut page = vec![0u8; page.unwrap_or(geometry.raw_page())];
        let mut reply = vec![0u8; REPLY_LEN];
        let mut erases = vec![0u8; geometry.blocks as usize];
        let mut unfinished = vec![false; geometry.blocks as usize];
        let buffers = Buffers {
            block: &mut block,
            page: &mut page,
            reply: &mut reply,
            erases: &mut erases,
            unfinished: &mut unfinished,
        };
        let finish = block_on(serve(&mut link, &mut chip, &mut ui, &info, buffers));
        assert!(
            chip.violations.is_empty(),
            "the chip saw: {:#?}",
            chip.violations
        );
        assert!(
            link.incoming.is_empty(),
            "serve ended with {} transfers left",
            link.incoming.len()
        );
        assert!(
            ui.0.contains(&Event::Restart) == (finish == Some(Finish::Restart)),
            "the screen does not show what happened"
        );
        // Shift+On comes back once after each unlock, and is never off while
        // the helper waits for a command that is not the one after it.
        let mut open = false;
        for event in &ui.0 {
            match event {
                Event::Unlocked => open = true,
                Event::Locked => assert!(std::mem::take(&mut open), "locked twice"),
                Event::Restart => assert!(!open, "restarted unlocked"),
                _ => {}
            }
        }
        Run {
            finish,
            link,
            chip,
            events: ui.0,
            erases,
            unfinished,
        }
    }
}

impl Run {
    /// The block results among what the helper sent.
    fn results(&self) -> Vec<BlockResult> {
        self.link
            .sent
            .iter()
            .filter_map(|transfer| BlockResult::decode(transfer).ok())
            .collect()
    }

    /// The statuses of the headers among what the helper sent.
    fn headers(&self) -> Vec<Status> {
        self.link
            .sent
            .iter()
            .filter_map(|transfer| Header::decode(transfer).ok())
            .map(|header| header.status)
            .collect()
    }

    fn count(&self, event: Event) -> usize {
        self.events.iter().filter(|&&e| e == event).count()
    }
}

fn command(command: Command) -> Transfer {
    Ok(command.encode().to_vec())
}

fn unlock() -> Transfer {
    command(Command::Unlock { soc_uid: UID })
}

fn restart() -> Transfer {
    command(Command::Restart)
}

fn write(first: u32, count: u32) -> Transfer {
    command(Command::WriteBlocks {
        first,
        count,
        fcb: false,
    })
}

fn write_fcb(block: u32) -> Transfer {
    command(Command::WriteBlocks {
        first: block,
        count: 1,
        fcb: true,
    })
}

fn erase(first: u32, count: u32) -> Transfer {
    command(Command::EraseBlocks { first, count })
}

fn check(first: u32, count: u32) -> Transfer {
    command(Command::CheckBlocks { first, count })
}

fn announce(first: u32, count: u32) -> Transfer {
    command(Command::Announce { first, count })
}

/// What the computer sends for a block: its pages, then the trailer.
fn transfer(pages: &[u8], block: u32, flags: u32) -> Transfer {
    let mut data = pages.to_vec();
    data.extend(WriteTrailer::new(pages, block, flags).encode());
    Ok(data)
}

/// A block as HP leaves some: pages `0..written` hold data, the others are
/// erased. Byte 2048 of each page, the bad-block mark's place, stays 0xFF.
fn pattern(block: u32, written: u32) -> Vec<u8> {
    let mut data = vec![0xFF; 135_168];
    for n in 0..written as usize {
        let page = &mut data[n * 2112..][..2112];
        for (i, byte) in page.iter_mut().enumerate() {
            *byte = (block as usize * 7 + n * 31 + i * 3) as u8;
        }
        page[2048] = 0xFF;
    }
    data
}

fn page_bytes(page: u32) -> Vec<u8> {
    (0..2112).map(|i| (page as usize * 31 + i) as u8).collect()
}

/// A chip whose pages in `blocks` hold [`page_bytes`].
fn patterned(blocks: Range<u32>) -> FakeChip {
    let mut chip = FakeChip::new();
    for page in blocks.start * 64..blocks.end * 64 {
        chip.set_page(page, &page_bytes(page));
    }
    chip
}

fn result(block: u32, status: Status) -> BlockResult {
    BlockResult {
        block,
        status,
        page: None,
        nand_status: 0,
        erases: 0,
        marks: [0xFF; 2],
        bits: 0,
        crc: 0,
        error: 0,
    }
}

#[test]
fn info_read_restart() {
    let run = Setup::new(patterned(2..4)).run(vec![
        command(Command::Info),
        command(Command::ReadBlocks { first: 2, count: 2 }),
        restart(),
    ]);
    assert_eq!(run.finish, Some(Finish::Restart));
    assert_eq!(run.link.sent.len(), 1 + 1 + 2 + 1);

    let reply = &run.link.sent[0];
    assert_eq!(reply.len(), HEADER_LEN + INFO_LEN);
    assert_eq!(
        Header::decode(reply),
        Ok(Header {
            status: Status::Ok,
            length: INFO_LEN as u32
        })
    );
    assert_eq!(Info::decode(&reply[HEADER_LEN..]), Ok(info()));

    let header = Header::decode(&run.link.sent[1]).unwrap();
    assert_eq!(run.link.sent[1].len(), HEADER_LEN);
    assert_eq!(header.status, Status::Ok);
    assert_eq!(header.length as usize, 2 * info().geometry.chunk());
    for (n, block) in [2u32, 3].into_iter().enumerate() {
        let chunk = &run.link.sent[2 + n];
        assert_eq!(chunk.len(), 135_184);
        let (data, trailer) = chunk.split_at(135_168);
        for p in 0..64 {
            assert_eq!(data[p * 2112..][..2112], page_bytes(block * 64 + p as u32));
        }
        assert_eq!(
            Trailer::decode(trailer),
            Ok(Trailer {
                block,
                status: 0,
                crc: crc32(data)
            })
        );
    }
    assert_eq!(run.chip.log, (128..256).map(Op::Read).collect::<Vec<_>>());
    assert_eq!(
        Header::decode(&run.link.sent[4]).unwrap().status,
        Status::Ok
    );
    assert_eq!(
        run.events,
        [
            Event::Waiting,
            Event::Info,
            Event::Waiting,
            Event::Read {
                block: 2,
                first: 2,
                count: 2
            },
            Event::Read {
                block: 3,
                first: 2,
                count: 2
            },
            Event::Waiting,
            Event::Restart,
        ]
    );
}

#[test]
fn page_that_fails() {
    let mut chip = patterned(1..2);
    chip.read_errors.insert(64 + 5, (0, u32::MAX, 7));
    let run = Setup::new(chip).run(vec![
        command(Command::ReadBlocks { first: 1, count: 1 }),
        restart(),
    ]);
    // The other pages are still read and sent.
    assert_eq!(run.chip.log.len(), 64);
    let chunk = &run.link.sent[1];
    let (data, trailer) = chunk.split_at(135_168);
    assert!(data[5 * 2112..6 * 2112].iter().all(|&b| b == 0xFF));
    assert_eq!(data[6 * 2112..7 * 2112], page_bytes(64 + 6));
    let trailer = Trailer::decode(trailer).unwrap();
    assert_eq!(trailer.failed_page(), Some((5, 7)));
    assert_eq!(trailer.crc, crc32(data));
    assert!(run.events.contains(&Event::ReadError {
        block: 1,
        status: Trailer::read_error(5, 7)
    }));
}

#[test]
fn refusals() {
    let mut no_nand = info();
    no_nand.nand_error = 3;
    let mut not_ready = info();
    not_ready.nand_status = 0;
    let mut flagged = Command::EraseBlocks {
        first: 2000,
        count: 1,
    }
    .encode()
    .to_vec();
    flagged[6] = 1;
    let read = |first, count| command(Command::ReadBlocks { first, count });
    // Each alone, without an unlock before it.
    let alone: Vec<(Transfer, Info, Status)> = vec![
        (Ok(b"hello".to_vec()), info(), Status::BadCommand),
        (Ok(vec![0; COMMAND_LEN + 1]), info(), Status::BadCommand),
        (Ok(flagged), info(), Status::BadCommand),
        (read(4095, 2), info(), Status::OutOfRange),
        (read(0, 0), info(), Status::OutOfRange),
        (read(u32::MAX, 2), info(), Status::OutOfRange),
        (read(0, 1), no_nand, Status::NoNand),
        (check(4095, 2), info(), Status::OutOfRange),
        (check(0, 0), info(), Status::OutOfRange),
        (check(0, 1), no_nand, Status::NoNand),
        (announce(4095, 2), info(), Status::OutOfRange),
        (announce(0, 0), info(), Status::OutOfRange),
        (announce(u32::MAX, 2), info(), Status::OutOfRange),
        (announce(0, 1), no_nand, Status::NoNand),
        (write(2000, 1), info(), Status::Locked),
        (erase(2000, 1), info(), Status::Locked),
        (write_fcb(0), info(), Status::Locked),
        (
            command(Command::Unlock { soc_uid: UID + 1 }),
            info(),
            Status::Locked,
        ),
        (unlock(), no_nand, Status::Locked),
        (unlock(), not_ready, Status::Locked),
    ];
    for (n, (transfer, info, status)) in alone.into_iter().enumerate() {
        let run = Setup {
            info,
            ..Setup::new(FakeChip::g2())
        }
        .run(vec![transfer, restart()]);
        assert!(run.chip.log.is_empty(), "case {n}");
        assert_eq!(
            Header::decode(&run.link.sent[0]),
            Ok(Header { status, length: 0 }),
            "case {n}"
        );
        assert!(run.events.contains(&Event::Refused(status)), "case {n}");
        assert_eq!(run.count(Event::Unlocked), 0, "case {n}");
    }

    // Right after an unlock: the blocks 0-3 (rule 5), and the range.
    let unlocked: Vec<(Transfer, Status)> = vec![
        (write(0, 1), Status::Reserved),
        (write(3, 2), Status::Reserved),
        (erase(0, 1), Status::Reserved),
        (erase(2, 4), Status::Reserved),
        (write_fcb(4), Status::Reserved),
        (
            command(Command::WriteBlocks {
                first: 0,
                count: 2,
                fcb: true,
            }),
            Status::Reserved,
        ),
        (write(4095, 2), Status::OutOfRange),
        (erase(5000, 1), Status::OutOfRange),
        (write(2000, 0), Status::OutOfRange),
    ];
    for (n, (transfer, status)) in unlocked.into_iter().enumerate() {
        let run = Setup::new(FakeChip::g2()).run(vec![unlock(), transfer, restart()]);
        assert!(run.chip.log.is_empty(), "case {n}");
        assert_eq!(run.headers(), [Status::Ok, status, Status::Ok], "case {n}");
        assert!(run.link.io.iter().all(|io| *io != Io::ReceiveBlock));
        assert_eq!(run.count(Event::Unlocked), 1, "case {n}");
        assert_eq!(run.count(Event::Locked), 1, "case {n}");
    }

    // Info still works without a NAND: it says why.
    let run = Setup {
        info: no_nand,
        ..Setup::new(FakeChip::g2())
    }
    .run(vec![command(Command::Info), restart()]);
    assert_eq!(
        Info::decode(&run.link.sent[0][HEADER_LEN..])
            .unwrap()
            .nand_error,
        3
    );
}

#[test]
fn small_buffers() {
    for transfer in [
        check(4, 1),
        command(Command::ReadBlocks { first: 4, count: 1 }),
        announce(4, 1),
    ] {
        let run = Setup {
            page: Some(2111),
            ..Setup::new(FakeChip::g2())
        }
        .run(vec![transfer, restart()]);
        assert_eq!(run.headers(), [Status::Internal, Status::Ok]);
        assert!(run.chip.log.is_empty());
    }
}

#[test]
fn link_lost() {
    // A reset while waiting, and one in the middle of a read (the third
    // send: the header, block 0, then block 1 fails): the read stops,
    // and the next command is answered.
    let run = Setup {
        fail_send: Some(2),
        ..Setup::new(patterned(0..3))
    }
    .run(vec![
        Err(LinkError::Reset),
        command(Command::ReadBlocks { first: 0, count: 3 }),
        command(Command::Info),
        restart(),
    ]);
    assert_eq!(run.finish, Some(Finish::Restart));
    assert_eq!(run.chip.log.len(), 128);
    assert_eq!(run.link.sent.len(), 4); // header, block 0, info, restart
    assert!(run.events.contains(&Event::LinkLost(LinkError::Reset)));
    assert_eq!(Info::decode(&run.link.sent[2][HEADER_LEN..]), Ok(info()));
}

#[test]
fn write_one_block() {
    // A block like HP leaves some: 14 pages written, the rest erased.
    let data = pattern(2000, 14);
    let mut chip = FakeChip::g2();
    chip.set_block(2000, &pattern(2000 + 1, 64));
    let run = Setup::new(chip).run(vec![
        unlock(),
        write(2000, 1),
        transfer(&data, 2000, 0),
        restart(),
    ]);
    assert!(run.chip.block(2000) == data);
    let trailer = WriteTrailer::new(&data, 2000, 0);
    assert_eq!(
        run.results(),
        [BlockResult {
            nand_status: 0xE0,
            erases: 1,
            crc: trailer.crc,
            ..result(2000, Status::Ok)
        }]
    );
    assert_eq!(run.headers(), [Status::Ok, Status::Ok, Status::Ok]);
    assert_eq!(
        Header::decode(&run.link.sent[1]),
        Ok(Header {
            status: Status::Ok,
            length: RESULT_LEN as u32
        })
    );
    assert_eq!(run.erases[2000], 1);
    assert_eq!(run.chip.erases[&2000], 1);

    // The marks, the erase and its check, each page that has data
    // programmed and read back, then the whole block again.
    let p0 = 2000 * 64;
    let mut expected = vec![Op::Read(p0), Op::Read(p0 + 1), Op::Erase(2000)];
    expected.extend((p0..p0 + 64).map(Op::Read));
    for page in p0..p0 + 14 {
        expected.extend([Op::Program(page), Op::Read(page)]);
    }
    expected.extend((p0..p0 + 64).map(Op::Read));
    assert_eq!(run.chip.log, expected);

    let result = run.results()[0];
    assert_eq!(
        run.events,
        [
            Event::Waiting,
            Event::Unlocked,
            Event::Waiting,
            Event::Block {
                kind: Kind::Write,
                first: 2000,
                count: 1,
                result
            },
            Event::Locked,
            Event::Waiting,
            Event::Restart,
        ]
    );
}

/// Rule 7: the erased pages are left alone, so that HP can go on writing
/// the block where it stopped.
#[test]
fn erased_pages_stay_open() {
    let data = pattern(2000, 14);
    let mut run = Setup::new(FakeChip::g2()).run(vec![
        unlock(),
        write(2000, 1),
        transfer(&data, 2000, 0),
        restart(),
    ]);
    let next = pattern(2000, 15)[14 * 2112..15 * 2112].to_vec();
    let done = block_on(run.chip.program_page(2000 * 64 + 14, &next)).unwrap();
    assert_eq!(done.map(|done| done.ready), Ok(0xE0));
    assert!(run.chip.violations.is_empty(), "{:?}", run.chip.violations);
}

/// Rule 8: the next block may come only after the last one's result.
#[test]
fn one_block_at_a_time() {
    let (a, b) = (pattern(2000, 64), pattern(2001, 3));
    let run = Setup::new(FakeChip::g2()).run(vec![
        unlock(),
        write(2000, 2),
        transfer(&a, 2000, 0),
        transfer(&b, 2001, 0),
        restart(),
    ]);
    assert!(run.chip.block(2000) == a && run.chip.block(2001) == b);
    assert_eq!(
        run.link.io,
        [
            Io::Receive(Wait::Long),
            Io::Send(HEADER_LEN, Wait::Long),
            Io::Receive(Wait::Short),
            Io::Send(HEADER_LEN, Wait::Short),
            Io::ReceiveBlock,
            Io::Send(RESULT_LEN, Wait::Short),
            Io::ReceiveBlock,
            Io::Send(RESULT_LEN, Wait::Long),
            Io::Receive(Wait::Long),
            Io::Send(HEADER_LEN, Wait::Long),
        ]
    );
    let statuses: Vec<_> = run.results().iter().map(|r| r.status).collect();
    assert_eq!(statuses, [Status::Ok, Status::Ok]);
}

/// Rule 8: a block whose transfer does not fit is not touched, and the
/// command ends there.
#[test]
fn bad_transfers() {
    let data = pattern(2000, 64);
    let whole = transfer(&data, 2000, 0).unwrap();
    let mut short = whole.clone();
    short.pop();
    let mut changed = whole.clone();
    changed[5000] ^= 1;
    let mut no_trailer = whole.clone();
    no_trailer[135_168] = b'X';
    let cases = [
        short,
        changed,
        no_trailer,
        transfer(&data, 2001, 0).unwrap(),
        transfer(&data, 2000, 1).unwrap(),
        Vec::new(),
    ];
    for (n, bad) in cases.into_iter().enumerate() {
        let mut chip = FakeChip::g2();
        chip.set_block(2000, &pattern(7, 64));
        let run = Setup::new(chip).run(vec![unlock(), write(2000, 2), Ok(bad), restart()]);
        assert_eq!(
            run.results(),
            [result(2000, Status::BadTransfer)],
            "case {n}"
        );
        assert!(run.chip.log.is_empty(), "case {n}");
        assert!(run.chip.block(2000) == pattern(7, 64), "case {n}");
        let blocks = run.link.io.iter().filter(|io| **io == Io::ReceiveBlock);
        assert_eq!(blocks.count(), 1, "case {n}");
    }
}

/// Rule 2: an unlock covers the one command after it.
#[test]
fn unlock_covers_one_command() {
    let data = pattern(2000, 3);
    let run = Setup::new(FakeChip::g2()).run(vec![
        // Used up by the Info.
        unlock(),
        command(Command::Info),
        write(2000, 1),
        // Dropped by the reset.
        unlock(),
        Err(LinkError::Reset),
        write(2000, 1),
        // Used by the write.
        unlock(),
        write(2000, 1),
        transfer(&data, 2000, 0),
        write(2001, 1),
        erase(2000, 1),
        restart(),
    ]);
    assert_eq!(
        run.headers(),
        [
            Status::Ok,
            Status::Ok,
            Status::Locked,
            Status::Ok,
            Status::Locked,
            Status::Ok,
            Status::Ok,
            Status::Locked,
            Status::Locked,
            Status::Ok,
        ]
    );
    let p0 = 2000 * 64;
    assert_eq!(
        run.chip.changes(),
        [
            Op::Erase(2000),
            Op::Program(p0),
            Op::Program(p0 + 1),
            Op::Program(p0 + 2)
        ]
    );
    assert_eq!(run.count(Event::Unlocked), 3);
    assert_eq!(run.count(Event::Locked), 3);
}

/// Rule 4, and test A of `PLAN.md`: marked blocks are reported and never
/// erased or written.
#[test]
fn marked_blocks_are_never_touched() {
    let mut chip = FakeChip::g2();
    chip.read_errors.insert(2001 * 64 + 1, (0, u32::MAX, 9));
    let mut incoming = vec![check(0, 5)];
    incoming.extend(G2_BAD.map(|block| check(block, 1)));
    incoming.extend([
        check(2001, 1),
        unlock(),
        erase(1215, 1),
        unlock(),
        write(1664, 1),
        transfer(&pattern(1664, 2), 1664, 0),
        unlock(),
        erase(1214, 2),
        unlock(),
        write(2001, 1),
        transfer(&pattern(2001, 2), 2001, 0),
        restart(),
    ]);
    // The erase of 1214-1215 changed the flash and did not finish.
    let run = Setup::new(chip).run_unfinished(incoming);
    let results = run.results();
    for block in 0..4 {
        assert_eq!(
            results[block as usize],
            BlockResult {
                marks: [0x00, 0xFF],
                bits: RESULT_FCB,
                ..result(block, Status::MarkedBad)
            }
        );
    }
    assert_eq!(results[4], result(4, Status::Ok));
    for (n, block) in G2_BAD.into_iter().enumerate() {
        assert_eq!(
            results[5 + n],
            BlockResult {
                marks: [0x00, 0x00],
                ..result(block, Status::MarkedBad)
            }
        );
    }
    let unreadable = BlockResult {
        bits: RESULT_UNREADABLE,
        error: 9,
        ..result(2001, Status::MarkedBad)
    };
    assert_eq!(results[9], unreadable);
    let factory = BlockResult {
        marks: [0x00, 0x00],
        ..result(1215, Status::MarkedBad)
    };
    assert_eq!(results[10], factory);
    assert_eq!(
        results[11],
        BlockResult {
            block: 1664,
            ..factory
        }
    );
    // 1214 is erased, then 1215 stops the command.
    assert_eq!(results[12].status, Status::Ok);
    assert_eq!(results[13], factory);
    assert_eq!(results[14], unreadable);
    assert_eq!(results.len(), 15);
    assert_eq!(run.chip.changes(), [Op::Erase(1214)]);
}

/// Rule 5: the FCB blocks, one at a time with the flag.
#[test]
fn fcb_blocks() {
    let mut chip = FakeChip::g2();
    let fcb = |seed| {
        let mut data = vec![0xFF; 135_168];
        data[..2112].copy_from_slice(&FakeChip::new().fcb_page(seed));
        data
    };
    let mut no_signature = fcb(0x22);
    no_signature[36] = b'X';
    let mut more = fcb(0x22);
    more[5 * 2112 + 7] = 0;
    // Block 3 as a block the factory marked bad would look; block 0 holds
    // something that is neither an FCB nor erased; block 2 is erased.
    chip.mark_factory_bad(3);
    let mut garbage = pattern(0, 1)[..2112].to_vec();
    garbage[36] = 0;
    chip.set_page(0, &garbage);
    chip.wipe(2);
    let run = Setup::new(chip).run(vec![
        unlock(),
        write_fcb(1),
        transfer(&fcb(0x11), 1, 1),
        unlock(),
        write_fcb(2),
        transfer(&no_signature, 2, 1),
        unlock(),
        write_fcb(2),
        transfer(&more, 2, 1),
        unlock(),
        write_fcb(3),
        transfer(&fcb(0x33), 3, 1),
        unlock(),
        write_fcb(0),
        transfer(&fcb(0x44), 0, 1),
        unlock(),
        write_fcb(2),
        transfer(&fcb(0x22), 2, 1),
        restart(),
    ]);
    let results = run.results();
    let summary: Vec<_> = results.iter().map(|r| (r.block, r.status)).collect();
    assert_eq!(
        summary,
        [
            (1, Status::Ok),
            (2, Status::Reserved),
            (2, Status::Reserved),
            (3, Status::MarkedBad),
            (0, Status::Reserved),
            (2, Status::Ok),
        ]
    );
    // HP's FCB looked like this before it was replaced.
    assert_eq!(results[0].marks, [0x00, 0xFF]);
    assert_eq!(results[0].bits, RESULT_FCB);
    // What is not erased in block 0.
    assert_eq!((results[4].page, results[4].error), (Some(0), 0));
    assert!(run.chip.block(1) == fcb(0x11));
    assert!(run.chip.block(2) == fcb(0x22));
    assert_eq!(
        run.chip.changes(),
        [
            Op::Erase(1),
            Op::Program(64),
            Op::Erase(2),
            Op::Program(128)
        ]
    );
}

/// Rule 5: a block 0-3 whose pages can't be read is left alone, and the
/// result says which page, and the driver's error.
#[test]
fn fcb_block_that_does_not_read() {
    let mut chip = FakeChip::g2();
    chip.wipe(2);
    chip.read_errors.insert(2 * 64 + 5, (0, u32::MAX, 7));
    let mut data = vec![0xFF; 135_168];
    data[..2112].copy_from_slice(&FakeChip::new().fcb_page(0x22));
    let run = Setup::new(chip).run(vec![
        unlock(),
        write_fcb(2),
        transfer(&data, 2, 1),
        restart(),
    ]);
    assert_eq!(
        run.results(),
        [BlockResult {
            page: Some(5),
            error: 7,
            ..result(2, Status::Reserved)
        }]
    );
    assert!(run.chip.changes().is_empty());
}

/// Rule 6: at most `MAX_ERASES` erases of a block per session.
#[test]
fn erase_cap() {
    let mut incoming = Vec::new();
    for _ in 0..4 {
        incoming.extend([unlock(), erase(2000, 1)]);
    }
    incoming.extend([
        unlock(),
        write(2000, 1),
        transfer(&pattern(2000, 1), 2000, 0),
        restart(),
    ]);
    let run = Setup::new(FakeChip::g2()).run(incoming);
    let summary: Vec<_> = run.results().iter().map(|r| (r.status, r.erases)).collect();
    assert_eq!(
        summary,
        [
            (Status::Ok, 1),
            (Status::Ok, 2),
            (Status::Ok, 3),
            (Status::TooManyErases, 3),
            (Status::TooManyErases, 3),
        ]
    );
    assert_eq!(run.chip.erases[&2000], 3);
    assert_eq!(run.erases[2000], 3);
}

#[test]
fn erase_blocks() {
    let mut chip = FakeChip::g2();
    chip.set_block(2000, &pattern(1, 64));
    chip.set_block(2001, &pattern(2, 5));
    let run = Setup::new(chip).run(vec![unlock(), erase(2000, 2), restart()]);
    assert!(run.chip.erased(2000) && run.chip.erased(2001));
    let ok = |block| BlockResult {
        nand_status: 0xE0,
        erases: 1,
        ..result(block, Status::Ok)
    };
    assert_eq!(run.results(), [ok(2000), ok(2001)]);
    assert_eq!(run.chip.changes(), [Op::Erase(2000), Op::Erase(2001)]);
}

/// Rules 1 and 10: what the chip reports, and what reads back.
#[test]
fn failures() {
    let p0 = 2000 * 64;
    let data = pattern(2000, 14);
    let programs = |pages: Range<u32>| {
        let mut changes = vec![Op::Erase(2000)];
        changes.extend(pages.map(|n| Op::Program(p0 + n)));
        changes
    };
    // What goes wrong; the result's status, page, NAND status and driver
    // error; what the chip was asked to change.
    type Case = (fn(&mut FakeChip), Status, Option<u16>, u8, u16, Vec<Op>);
    let cases: Vec<Case> = vec![
        (
            |chip| _ = chip.fail_erase.insert(2000),
            Status::EraseFailed,
            None,
            0xE1,
            0,
            programs(0..0),
        ),
        (
            |chip| _ = chip.timeout_erase.insert(2000),
            Status::Unknown,
            None,
            0,
            ERASE_BUSY,
            programs(0..0),
        ),
        (
            |chip| _ = chip.fail_program.insert(2000 * 64 + 3),
            Status::ProgramFailed,
            Some(3),
            0xE1,
            0,
            programs(0..4),
        ),
        // Not the status of page 2.
        (
            |chip| _ = chip.timeout_program.insert(2000 * 64 + 3),
            Status::Unknown,
            Some(3),
            0,
            PROGRAM_BUSY,
            programs(0..4),
        ),
        (
            |chip| _ = chip.weak.insert(2000 * 64 + 5),
            Status::VerifyFailed,
            Some(5),
            0xE0,
            0,
            programs(0..6),
        ),
        // Page 5's reads: the erase check, the program's check, the
        // whole block at the end.
        (
            |chip| _ = chip.flips.insert(2000 * 64 + 5, (0, 1)),
            Status::Ok,
            None,
            0xE0,
            0,
            programs(0..14),
        ),
        (
            |chip| _ = chip.flips.insert(2000 * 64 + 5, (0, 2)),
            Status::VerifyFailed,
            Some(5),
            0xE0,
            0,
            programs(0..0),
        ),
        (
            |chip| _ = chip.flips.insert(2000 * 64 + 5, (1, 1)),
            Status::Ok,
            None,
            0xE0,
            0,
            programs(0..14),
        ),
        (
            |chip| _ = chip.flips.insert(2000 * 64 + 5, (1, 2)),
            Status::VerifyFailed,
            Some(5),
            0xE0,
            0,
            programs(0..6),
        ),
        (
            |chip| _ = chip.flips.insert(2000 * 64 + 5, (2, 1)),
            Status::VerifyFailed,
            None,
            0xE0,
            0,
            programs(0..14),
        ),
        (
            |chip| _ = chip.read_errors.insert(2000 * 64 + 20, (0, 1, 3)),
            Status::Ok,
            None,
            0xE0,
            0,
            programs(0..14),
        ),
        // A check's read that fails twice: its error goes along. Page 20
        // is read by the erase's check, page 5 by it, after its program,
        // and with the whole block at the end.
        (
            |chip| _ = chip.read_errors.insert(2000 * 64 + 20, (0, 2, 3)),
            Status::VerifyFailed,
            Some(20),
            0xE0,
            3,
            programs(0..0),
        ),
        (
            |chip| _ = chip.read_errors.insert(2000 * 64 + 5, (1, 2, 4)),
            Status::VerifyFailed,
            Some(5),
            0xE0,
            4,
            programs(0..6),
        ),
        (
            |chip| _ = chip.read_errors.insert(2000 * 64 + 5, (2, 1, 5)),
            Status::VerifyFailed,
            Some(5),
            0xE0,
            5,
            programs(0..14),
        ),
        // Once read, but not as written: no error code.
        (
            |chip| {
                chip.read_errors.insert(2000 * 64 + 5, (1, 1, 6));
                chip.weak.insert(2000 * 64 + 5);
            },
            Status::VerifyFailed,
            Some(5),
            0xE0,
            0,
            programs(0..6),
        ),
        // A read that does nothing can't pass for 0xFF that the page
        // before left in the buffer.
        (
            |chip| _ = chip.lazy.insert(2000 * 64 + 5),
            Status::VerifyFailed,
            Some(5),
            0xE0,
            0,
            programs(0..0),
        ),
        // The marks can't be read: the read's error goes along.
        (
            |chip| _ = chip.read_errors.insert(2000 * 64 + 1, (0, 1, 3)),
            Status::MarkedBad,
            None,
            0,
            3,
            Vec::new(),
        ),
    ];
    for (n, (inject, status, page, nand_status, error, changes)) in cases.into_iter().enumerate() {
        let mut chip = FakeChip::g2();
        inject(&mut chip);
        let setup = Setup::new(chip);
        let incoming = vec![
            unlock(),
            write(2000, 1),
            transfer(&data, 2000, 0),
            restart(),
        ];
        // Rule 13: no restart once the flash changed, unless all went well.
        let run = if status == Status::Ok || changes.is_empty() {
            setup.run(incoming)
        } else {
            setup.run_unfinished(incoming)
        };
        let result = run.results()[0];
        assert_eq!(
            (result.status, result.page, result.nand_status, result.error),
            (status, page, nand_status, error),
            "case {n}"
        );
        assert_eq!(run.chip.changes(), changes, "case {n}");
        if status == Status::Ok {
            assert!(run.chip.block(2000) == data, "case {n}");
            assert_eq!(result.crc, WriteTrailer::new(&data, 2000, 0).crc);
        }
    }
}

/// After a failure, the blocks after it are not even received.
#[test]
fn a_failure_ends_the_command() {
    let mut chip = FakeChip::g2();
    chip.fail_erase.insert(2000);
    let run = Setup::new(chip).run_unfinished(vec![
        unlock(),
        write(2000, 2),
        transfer(&pattern(2000, 1), 2000, 0),
        unlock(),
        erase(2000, 2),
        restart(),
    ]);
    let statuses: Vec<_> = run.results().iter().map(|r| r.status).collect();
    assert_eq!(statuses, [Status::EraseFailed, Status::EraseFailed]);
    assert_eq!(run.chip.changes(), [Op::Erase(2000), Op::Erase(2000)]);
    let blocks = run.link.io.iter().filter(|io| **io == Io::ReceiveBlock);
    assert_eq!(blocks.count(), 1);
}

/// Rule 13 on the helper's side too: no restart while an erase or write
/// that changed the flash has not finished all its blocks.
#[test]
fn no_restart_with_a_half_done_change() {
    let mut chip = FakeChip::g2();
    chip.fail_program.insert(2000 * 64 + 3);
    let run = Setup::new(chip).run(vec![
        unlock(),
        write(2000, 1),
        transfer(&pattern(2000, 8), 2000, 0),
        restart(),
        // Neither a check nor a refused command makes it whole.
        check(2000, 1),
        erase(2000, 1),
        restart(),
        // An erase that finishes all its blocks does.
        unlock(),
        erase(2000, 1),
        restart(),
    ]);
    assert_eq!(
        run.headers(),
        [
            Status::Ok,
            Status::Ok,
            Status::Unfinished,
            Status::Ok,
            Status::Locked,
            Status::Unfinished,
            Status::Ok,
            Status::Ok,
            Status::Ok,
        ]
    );
    let statuses: Vec<_> = run.results().iter().map(|r| r.status).collect();
    assert_eq!(statuses, [Status::ProgramFailed, Status::Ok, Status::Ok]);
    assert!(run.chip.erased(2000));
    assert_eq!(run.count(Event::Restart), 1);

    // A command that stops before it changes anything leaves it as it was.
    let run = Setup::new(FakeChip::g2()).run(vec![
        unlock(),
        erase(2000, 1),
        unlock(),
        write(2001, 1),
        Err(LinkError::Reset),
        unlock(),
        erase(1215, 1),
        restart(),
    ]);
    assert_eq!(run.chip.changes(), [Op::Erase(2000)]);
}

/// Rule 13, block by block: a block that an erase or write left half done
/// keeps the helper from restarting until that block ends well, whatever
/// else ends well in between.
#[test]
fn unfinished_blocks() {
    // Block 12 half written; an erase of another block changes nothing.
    let mut chip = FakeChip::g2();
    chip.fail_program.insert(12 * 64 + 3);
    let run = Setup::new(chip).run(vec![
        unlock(),
        write(12, 1),
        transfer(&pattern(12, 8), 12, 0),
        unlock(),
        erase(2400, 1),
        restart(),
        unlock(),
        erase(12, 1),
        restart(),
    ]);
    assert_eq!(
        run.headers(),
        [
            Status::Ok,
            Status::Ok,
            Status::Ok,
            Status::Ok,
            Status::Unfinished,
            Status::Ok,
            Status::Ok,
            Status::Ok,
        ]
    );
    let statuses: Vec<_> = run.results().iter().map(|r| r.status).collect();
    assert_eq!(statuses, [Status::ProgramFailed, Status::Ok, Status::Ok]);
    assert!(!run.unfinished.contains(&true));

    // Block 12 written, then the link goes before block 13 comes: the
    // flash holds a new block 12 and an old block 13.
    let run = Setup::new(FakeChip::g2()).run_unfinished(vec![
        unlock(),
        write(12, 2),
        transfer(&pattern(12, 8), 12, 0),
        Err(LinkError::Reset),
        restart(),
    ]);
    assert_eq!(run.results()[0].status, Status::Ok);
    assert!(!run.unfinished[12] && run.unfinished[13]);
    let run = Setup::new(FakeChip::g2()).run(vec![
        unlock(),
        write(12, 2),
        transfer(&pattern(12, 8), 12, 0),
        Err(LinkError::Reset),
        unlock(),
        write(13, 1),
        transfer(&pattern(13, 8), 13, 0),
        restart(),
    ]);
    assert!(run.chip.block(13) == pattern(13, 8));

    // An erase that is refused before it starts marks nothing, nor do the
    // blocks of a command that stops before its first erase.
    let mut incoming = Vec::new();
    for _ in 0..4 {
        incoming.extend([unlock(), erase(2000, 1)]);
    }
    incoming.extend([unlock(), erase(1215, 2), restart()]);
    let run = Setup::new(FakeChip::g2()).run(incoming);
    let statuses: Vec<_> = run.results().iter().map(|r| r.status).collect();
    assert_eq!(
        statuses,
        [
            Status::Ok,
            Status::Ok,
            Status::Ok,
            Status::TooManyErases,
            Status::MarkedBad
        ]
    );
    assert!(!run.unfinished.contains(&true));
}

/// Rule 13 for a job of several commands: from its first erase on, all the
/// blocks it announced are unfinished, so that nothing restarts the
/// calculator between two commands, whatever comes there.
#[test]
fn announced_blocks() {
    use Status::{Ok as Done, Unfinished};
    // What `Info` and the screen say about unfinished blocks, in order.
    let told = |run: &Run| -> (Vec<u32>, Vec<u32>) {
        let info = run.link.sent.iter().filter_map(|transfer| {
            let body = transfer.get(HEADER_LEN..)?;
            Some(Info::decode(body).ok()?.unfinished)
        });
        let screen = run.events.iter().filter_map(|event| match event {
            Event::Unfinished(blocks) => Some(*blocks),
            _ => None,
        });
        (info.collect(), screen.collect())
    };
    let ask = || command(Command::Info);
    let write_all = |range: Range<u32>| {
        let mut all = vec![unlock(), write(range.start, range.len() as u32)];
        all.extend(range.map(|n| transfer(&pattern(n, 3), n, 0)));
        all
    };

    // Blocks 13 and 14, then 12, as an install or a restore of HP's program
    // orders them. The link is lost after 13 and 14.
    let mut incoming = vec![announce(13, 2), announce(12, 1), ask()];
    incoming.extend(write_all(13..15));
    incoming.extend([Err(LinkError::Disconnected), ask(), restart()]);
    // Commands that finish others change nothing about block 12.
    incoming.extend([check(12, 1), unlock(), erase(2000, 1), restart()]);
    incoming.extend(write_all(12..13));
    incoming.extend([ask(), restart()]);
    let run = Setup::new(FakeChip::g2()).run(incoming);
    let headers: Vec<Status> = [
        &[Done; 3][..],
        &[Done, Done, Done, Unfinished],
        &[Done, Done, Done, Unfinished],
        &[Done, Done, Done, Done],
    ]
    .concat();
    assert_eq!(run.headers(), headers);
    assert_eq!(told(&run), (vec![0, 1, 0], vec![1, 0]));
    for n in 12..15 {
        assert!(run.chip.block(n) == pattern(n, 3), "{n}");
    }

    // The announcement alone changes nothing: a restart does no harm, also
    // after an erase that was refused.
    let run = Setup::new(FakeChip::g2()).run(vec![
        announce(1215, 2),
        unlock(),
        erase(1215, 1),
        ask(),
        restart(),
    ]);
    assert_eq!(run.results()[0].status, Status::MarkedBad);
    assert_eq!(told(&run), (vec![0], vec![]));
    assert_eq!(run.chip.changes(), []);
    let set: Vec<usize> = (0..4096).filter(|&n| run.unfinished[n]).collect();
    assert_eq!(set, [1215, 1216]);

    // Nor after another job that ended well.
    let mut incoming = vec![announce(12, 1)];
    incoming.extend(write_all(12..13));
    incoming.extend([announce(13, 1), ask(), restart()]);
    let run = Setup::new(FakeChip::g2()).run(incoming);
    assert_eq!(told(&run), (vec![0], vec![]));

    // It counts, even if its answer gets lost.
    let run = Setup {
        fail_send: Some(0),
        ..Setup::new(FakeChip::g2())
    }
    .run_unfinished(vec![announce(4095, 1), unlock(), erase(2000, 1), restart()]);
    assert!(run.unfinished[4095]);
    assert_eq!(told(&run), (vec![], vec![1]));

    // A write that fails leaves its block unfinished; an erase that ends
    // well finishes one too. The FCB's blocks may be announced as well.
    let mut chip = FakeChip::g2();
    chip.fail_program.insert(2000 * 64 + 1);
    let mut fcb = vec![0xFF; 135_168];
    fcb[..2112].copy_from_slice(&chip.fcb_page(0x11));
    let run = Setup::new(chip).run(vec![
        announce(0, 1),
        announce(2000, 1),
        unlock(),
        write(2000, 1),
        transfer(&pattern(2000, 3), 2000, 0),
        ask(),
        unlock(),
        erase(2000, 1),
        ask(),
        unlock(),
        write_fcb(0),
        transfer(&fcb, 0, 1),
        restart(),
    ]);
    assert_eq!(told(&run), (vec![2, 1], vec![2, 1, 0]));

    // It comes before the unlock, which covers the next command only.
    let run = Setup::new(FakeChip::g2()).run(vec![
        unlock(),
        announce(2000, 1),
        erase(2000, 1),
        restart(),
    ]);
    assert_eq!(run.headers(), [Done, Done, Status::Locked, Done]);
    assert_eq!(run.chip.changes(), []);
}

/// Rule 10: a read sends what the chip holds, never the block that a write
/// left in the buffer, even if the reads do nothing.
#[test]
fn reads_come_from_the_chip() {
    let data = pattern(2000, 64);
    let mut chip = FakeChip::g2();
    // Pages 0 and 1 read, so that the marks are fine.
    for n in 2..64 {
        chip.lazy.insert(2000 * 64 + n);
    }
    let run = Setup::new(chip).run_unfinished(vec![
        unlock(),
        write(2000, 1),
        transfer(&data, 2000, 0),
        command(Command::ReadBlocks {
            first: 2000,
            count: 1,
        }),
        restart(),
    ]);
    // The write's own checks see it first: page 2 does not read erased.
    let result = run.results()[0];
    assert_eq!(
        (result.status, result.page),
        (Status::VerifyFailed, Some(2))
    );
    let sent = run
        .link
        .sent
        .iter()
        .find(|transfer| transfer.len() == info().geometry.chunk())
        .unwrap();
    // Where the reads did nothing, every byte differs from what was
    // written, and none is 0xFF.
    let from = 2 * 2112;
    let pages = &sent[from..data.len()];
    assert!(
        pages
            .iter()
            .zip(&data[from..])
            .all(|(&sent, &written)| sent == turned(written) && sent != written && sent != 0xFF)
    );
}

/// Rule 10: reads that do nothing never pass for erased pages, not even
/// with the zeros the buffer starts with, and never send the block read
/// before them.
#[test]
fn reads_that_do_nothing() {
    let mut chip = FakeChip::g2();
    // Block 1999 holds data; block 2000 too, but only pages 0 and 1 read.
    let data = pattern(2000, 64);
    chip.set_block(1999, &pattern(1999, 64));
    chip.set_block(2000, &data);
    for n in 2..64 {
        chip.lazy.insert(2000 * 64 + n);
    }
    let run = Setup::new(chip).run(vec![
        command(Command::ReadBlocks {
            first: 2000,
            count: 1,
        }),
        command(Command::ReadBlocks {
            first: 1999,
            count: 2,
        }),
        restart(),
    ]);
    let chunk = info().geometry.chunk();
    let blocks: Vec<&Vec<u8>> = run
        .link
        .sent
        .iter()
        .filter(|transfer| transfer.len() == chunk)
        .collect();
    assert_eq!(blocks.len(), 3);
    let from = 2 * 2112;
    let to = data.len();
    // The first read: the buffer held zeros.
    assert_eq!(blocks[0][..from], data[..from]);
    assert!(blocks[0][from..to].iter().all(|&byte| byte == 0x5A));
    // After block 1999: what it held, turned around.
    assert!(blocks[1][..to] == pattern(1999, 64));
    assert!(
        blocks[2][from..to]
            .iter()
            .zip(&blocks[1][from..to])
            .all(|(&sent, &before)| sent == turned(before) && sent != 0xFF)
    );
    // Their CRCs say what was sent, as the helper can't tell.
    for block in blocks {
        let trailer = Trailer::decode(&block[to..]).unwrap();
        assert_eq!((trailer.status, trailer.crc), (0, crc32(&block[..to])));
    }
}

#[test]
fn turning_around() {
    for byte in 0..=255u8 {
        assert_ne!(turned(byte), byte);
        assert_ne!(turned(byte), 0xFF);
    }
    assert_eq!(turned(0x00), 0x5A);
    assert_eq!(turned(0xFF), 0x00);
    assert_eq!(turned(0x12), 0xED);
    // Longer than a piece, and not a whole number of them.
    let mut data: Vec<u8> = (0..1000).map(|i| (i * 7) as u8).collect();
    let before = data.clone();
    turn_around(&mut data);
    assert!(data.iter().zip(&before).all(|(&d, &b)| d == turned(b)));
}

/// Rule 13: a block that ended well is finished, even when its result
/// can't be sent.
#[test]
fn finished_when_the_result_is_lost() {
    let data = pattern(2000, 64);
    for (n, incoming) in [
        vec![
            unlock(),
            write(2000, 1),
            transfer(&data, 2000, 0),
            restart(),
        ],
        vec![unlock(), erase(2000, 1), restart()],
    ]
    .into_iter()
    .enumerate()
    {
        // Sends: the unlock's header, the command's header, then the result.
        let run = Setup {
            fail_send: Some(2),
            ..Setup::new(FakeChip::g2())
        }
        .run(incoming);
        assert!(
            run.events.contains(&Event::LinkLost(LinkError::Reset)),
            "case {n}"
        );
        assert!(!run.unfinished.contains(&true), "case {n}");
        assert_eq!(
            run.headers(),
            [Status::Ok, Status::Ok, Status::Ok],
            "case {n}"
        );
    }
}

/// A read that does nothing can't pass for an unmarked block: the page
/// buffer still holds 0xFF from the block before (rule 4).
#[test]
fn lazy_reads_of_marks() {
    let mut chip = FakeChip::g2();
    for n in 0..2 {
        chip.lazy.insert(1215 * 64 + n);
    }
    let run = Setup::new(chip).run(vec![
        unlock(),
        erase(1214, 1),
        unlock(),
        erase(1215, 1),
        check(1215, 1),
        restart(),
    ]);
    let marked = BlockResult {
        marks: [0x00, 0x00],
        ..result(1215, Status::MarkedBad)
    };
    assert_eq!(&run.results()[1..], [marked, marked]);
    assert_eq!(run.chip.changes(), [Op::Erase(1214)]);
}

/// Rule 1: status bit 7 must follow WP#, if it did at the start.
#[test]
fn write_protection() {
    let data = pattern(2000, 2);
    let session = || {
        vec![
            unlock(),
            write(2000, 1),
            transfer(&data, 2000, 0),
            unlock(),
            restart(),
        ]
    };
    // WP# high does not reach the chip, or WP# does not go low again:
    // writing is off for the rest of the session.
    for (n, (inject, nand_status)) in [
        ((|chip| chip.wp_ignored = true) as fn(&mut FakeChip), 0x60),
        (|chip| chip.wp_stuck = true, 0xE0),
    ]
    .into_iter()
    .enumerate()
    {
        let mut chip = FakeChip::g2();
        inject(&mut chip);
        let run = Setup::new(chip).run_unfinished(session());
        let result = run.results()[0];
        assert_eq!(
            (result.status, result.nand_status),
            (Status::WriteProtect, nand_status),
            "case {n}"
        );
        assert_eq!(run.chip.changes(), [Op::Erase(2000)], "case {n}");
        assert_eq!(
            run.headers(),
            [Status::Ok, Status::Ok, Status::Locked, Status::Unfinished],
            "case {n}"
        );
    }

    // A chip whose WP# never worked (status 0xe0 at the start): bit 7 is
    // only reported.
    let mut chip = FakeChip::g2();
    chip.wp_stuck = true;
    let mut unwired = info();
    unwired.nand_status = 0xE0;
    let run = Setup {
        info: unwired,
        ..Setup::new(chip)
    }
    .run(vec![
        unlock(),
        write(2000, 1),
        transfer(&data, 2000, 0),
        restart(),
    ]);
    let result = run.results()[0];
    assert_eq!((result.status, result.nand_status), (Status::Ok, 0xE0));
    assert!(run.chip.block(2000) == data);
}

/// Rule 11: a block whose result can't be sent is still finished, and the
/// unlock is gone.
#[test]
fn link_lost_during_write() {
    let data = pattern(2000, 64);
    // Sends: the unlock's header, the write's header, then the result.
    let run = Setup {
        fail_send: Some(2),
        ..Setup::new(FakeChip::g2())
    }
    .run_unfinished(vec![
        unlock(),
        write(2000, 2),
        transfer(&data, 2000, 0),
        write(2001, 1),
        restart(),
    ]);
    assert!(run.chip.block(2000) == data);
    assert_eq!(run.chip.log.len(), 2 + 1 + 64 + 2 * 64 + 64);
    assert!(run.events.contains(&Event::LinkLost(LinkError::Reset)));
    assert_eq!(
        run.headers(),
        [Status::Ok, Status::Ok, Status::Locked, Status::Unfinished]
    );
    assert_eq!(run.count(Event::Locked), 1);

    // Reset while the helper waits for the block: nothing happens to it.
    let run = Setup::new(FakeChip::g2()).run(vec![
        unlock(),
        write(2000, 1),
        Err(LinkError::Reset),
        restart(),
    ]);
    assert!(run.chip.log.is_empty());
    assert!(run.events.contains(&Event::LinkLost(LinkError::Reset)));
    assert_eq!(run.count(Event::Locked), 1);
}

/// Rule 11: while the helper is unlocked, it waits for the computer only a
/// short time, and it locks before the computer takes the last result: from
/// the last block's NAND work on, Shift+On may turn the calculator off.
#[test]
fn short_waits_while_unlocked() {
    use Wait::{Long, Short};
    let (header, result) = (HEADER_LEN, RESULT_LEN);
    // What one unlock and the command after it ask of the link.
    let io = |chip: FakeChip, incoming: Vec<Transfer>| {
        let mut all = vec![unlock()];
        all.extend(incoming);
        let run = Setup::new(chip).run_all(all);
        assert_eq!(run.count(Event::Unlocked), 1);
        assert_eq!(run.count(Event::Locked), 1);
        // The unlock itself, and the wait for what comes after.
        let io = run.link.io;
        assert_eq!(io[..2], [Io::Receive(Long), Io::Send(header, Long)]);
        assert_eq!(io[2], Io::Receive(Short));
        assert_eq!(io.last(), Some(&Io::Receive(Long)));
        io[3..io.len() - 1].to_vec()
    };

    let data = |block| transfer(&pattern(block, 2), block, 0);
    let written = io(FakeChip::g2(), vec![write(2000, 2), data(2000), data(2001)]);
    assert_eq!(
        written,
        [
            Io::Send(header, Short),
            Io::ReceiveBlock,
            Io::Send(result, Short),
            Io::ReceiveBlock,
            Io::Send(result, Long),
        ]
    );
    let erased = io(FakeChip::g2(), vec![erase(2000, 2)]);
    assert_eq!(
        erased,
        [
            Io::Send(header, Short),
            Io::Send(result, Short),
            Io::Send(result, Long),
        ]
    );

    // A block that fails is the last one, wherever it is.
    let mut chip = FakeChip::g2();
    chip.fail_erase.insert(2001);
    let failed = io(chip, vec![erase(2000, 3)]);
    assert_eq!(failed, erased);
    let mut chip = FakeChip::g2();
    chip.fail_program.insert(2000 * 64 + 1);
    let failed = io(chip, vec![write(2000, 3), data(2000)]);
    assert_eq!(
        failed,
        [
            Io::Send(header, Short),
            Io::ReceiveBlock,
            Io::Send(result, Long),
        ]
    );

    // The block does not come; a refusal; a check.
    let gone = io(FakeChip::g2(), vec![write(2000, 2), Err(LinkError::Failed)]);
    assert_eq!(gone, [Io::Send(header, Short), Io::ReceiveBlock]);
    let refused = io(FakeChip::g2(), vec![erase(0, 1)]);
    assert_eq!(refused, [Io::Send(header, Short)]);
    let checked = io(FakeChip::g2(), vec![check(2000, 2)]);
    assert_eq!(checked, erased);
}

/// Rule 11: the command after an unlock does not come in time. The helper
/// locks, and one that comes later is refused.
#[test]
fn no_command_after_an_unlock() {
    let run = Setup::new(FakeChip::g2()).run(vec![
        unlock(),
        Err(LinkError::Failed),
        erase(2000, 1),
        restart(),
    ]);
    assert!(run.chip.log.is_empty());
    assert_eq!(run.headers(), [Status::Ok, Status::Locked, Status::Ok]);
    assert_eq!(
        run.events,
        [
            Event::Waiting,
            Event::Unlocked,
            Event::Waiting,
            Event::Locked,
            Event::Waiting,
            Event::Refused(Status::Locked),
            Event::Waiting,
            Event::Restart,
        ]
    );
}
