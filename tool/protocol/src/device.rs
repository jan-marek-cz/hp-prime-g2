//! The helper's side: [`serve`] answers commands until it is told to restart.
//!
//! The helper binary brings the drivers: [`Link`] (USB), [`RawNand`] (the NAND
//! controller) and [`Ui`] (the screen). Here they are traits, so that the
//! whole command loop is tested on the computer with fakes, the NAND being
//! [`crate::fake::FakeChip`].
//!
//! Erasing and writing follow the safety rules of `PLAN.md` (section 2.1),
//! which the comments name by number:
//!
//! - nothing is erased or written without [`Command::Unlock`] right before
//!   (rule 2);
//! - a block with a bad-block mark is never erased or written, except an FCB
//!   block with [`crate::WRITE_FCB`] (rules 4 and 5);
//! - a block is erased at most [`MAX_ERASES`] times per session (rule 6);
//! - the erased pages of a block's data are not programmed, the others in
//!   order (rule 7);
//! - only a whole transfer whose trailer names this block, these flags and
//!   the CRC of its pages is written (rule 8);
//! - every erase and program is read back exactly, and the whole block once
//!   more at the end (rule 10);
//! - once a block's erase has begun, USB can't stop it: the link is used
//!   again only for the block's result; and while it is unlocked, it waits
//!   for the computer only a few seconds at a time (rule 11);
//! - no restart while a block is unfinished: one that an erase or write may
//!   have left half done, or that the computer announced for the same job
//!   ([`Command::Announce`]) and has not written yet (rule 13).

use crate::{
    BlockResult, COMMAND_LEN, Command, Crc32, FCB_BLOCKS, Geometry, HEADER_LEN, Header, INFO_LEN,
    Info, MAX_ERASES, RESULT_FCB, RESULT_LEN, RESULT_UNREADABLE, Status, Trailer, WRITE_FCB,
    WriteTrailer, fcb_signature, mark,
};

/// The smallest [`Buffers::reply`]: a [`Header`] and an [`Info`].
pub const REPLY_LEN: usize = HEADER_LEN + INFO_LEN;

/// Bits of the NAND's status byte (command 0x70). Bit 7: the chip is not
/// write protected (WP# is high).
pub const STATUS_WRITABLE: u8 = 0x80;
/// Bit 6: ready.
pub const STATUS_READY: u8 = 0x40;
/// Bit 0: the last erase or program failed.
pub const STATUS_FAILED: u8 = 0x01;

/// Why a transfer did not happen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkError {
    /// The computer sent [`crate::REQUEST_RESET`], or reset the bus, or
    /// changed the configuration: the current command is over.
    Reset,
    /// The cable was pulled (or never plugged in).
    Disconnected,
    /// The transfer failed on the helper's side: the USB controller
    /// reported an error, or the computer took too long for a
    /// [`Wait::Short`]. The current command is over; the driver shows the
    /// details.
    Failed,
}

/// How long a [`Link`] call may wait for the computer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wait {
    /// As long as it takes: the helper is locked, and the calculator can be
    /// turned off.
    Long,
    /// The helper is unlocked, and Shift+On is off: the driver gives up after
    /// a few seconds, with [`LinkError::Failed`], so that the helper locks
    /// again (`PLAN.md` rule 11).
    Short,
}

/// The USB connection to the computer.
#[allow(async_fn_in_trait)]
pub trait Link {
    /// Waits for the next transfer from the computer on [`crate::EP_OUT`]
    /// and copies it to `buf`. Returns its length; a longer transfer is cut
    /// to `buf.len()`, and [`serve`] treats that as a bad command.
    async fn receive(&mut self, buf: &mut [u8], wait: Wait) -> Result<usize, LinkError>;

    /// Waits for one block of a write on [`crate::EP_OUT`]: a transfer of
    /// `buf.len()` bytes ([`Geometry::write_chunk`]) that goes straight into
    /// `buf`, which is inside [`Buffers::block`]. Returns its length, which
    /// is less if a short packet ended it early. The computer may send the
    /// block only from this call on: the driver must not let it (prime the
    /// endpoint for it) before, nor while the block is being written
    /// (`PLAN.md` rule 8). Always a [`Wait::Short`].
    async fn receive_block(&mut self, buf: &mut [u8]) -> Result<usize, LinkError>;

    /// Sends `data` on [`crate::EP_IN`] as one transfer that ends with a
    /// short packet (zero-length if `data.len()` is a multiple of the packet
    /// size), and returns when the computer has taken all of it. `data` is
    /// always inside [`Buffers::block`] or [`Buffers::reply`], so the driver
    /// can hand it to the USB controller's DMA as it is.
    async fn send(&mut self, data: &[u8], wait: Wait) -> Result<(), LinkError>;
}

/// An error code of the NAND driver, not 0. The driver documents its codes;
/// they reach the computer in [`Trailer::status`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NandError(pub u16);

/// The chip's status bytes (command 0x70) around one erase or program.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Done {
    /// Read once the chip was ready again, with WP# still high: see
    /// [`STATUS_READY`], [`STATUS_FAILED`] and [`STATUS_WRITABLE`].
    pub ready: u8,
    /// Read again after WP# went low.
    pub protected: u8,
}

/// The NAND, without the ECC.
#[allow(async_fn_in_trait)]
pub trait RawNand {
    /// Reads page `page` (counted from the start of the chip) raw: its data
    /// and spare bytes, in the order they are on the chip. `buf.len()` is
    /// [`crate::Geometry::raw_page`]. `buf` is inside [`Buffers::block`] or
    /// [`Buffers::page`], so the driver can let its DMA write there.
    async fn read_page(&mut self, page: u32, buf: &mut [u8]) -> Result<(), NandError>;

    /// Erases block `block` (counted from the start of the chip) as
    /// `PLAN.md` rule 1 says: raises WP#, sends the erase, waits until the
    /// chip is ready, reads its status, lowers WP# and reads the status
    /// again. An error means the chip did not get ready in time or the
    /// controller failed: then the driver has reset the chip and lowered
    /// WP#, and the block's state is unknown.
    async fn erase_block(&mut self, block: u32) -> Result<Done, NandError>;

    /// Programs page `page` with `data`, one raw page in chip order as
    /// [`RawNand::read_page`] reads it, from inside [`Buffers::block`].
    /// Otherwise as [`RawNand::erase_block`].
    async fn program_page(&mut self, page: u32, data: &[u8]) -> Result<Done, NandError>;
}

/// Which command a [`BlockResult`] belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Check,
    Erase,
    Write,
}

/// What [`serve`] is doing, for the screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    /// Waiting for a command.
    Waiting,
    /// Sent [`Info`].
    Info,
    /// Read `block` (of `first`..`first + count`) and sent it.
    Read { block: u32, first: u32, count: u32 },
    /// A page of `block` could not be read; `status` is the trailer's.
    ReadError { block: u32, status: u32 },
    /// The computer reset the connection or went away during a command.
    LinkLost(LinkError),
    /// A command that was refused.
    Refused(Status),
    /// About to restart.
    Restart,
    /// [`Command::Unlock`] was answered: the next command may erase or
    /// write. Until [`Event::Locked`], Shift+On must not turn the calculator
    /// off (`PLAN.md` rule 3).
    Unlocked,
    /// Nothing is erased or written until the next unlock: the last block of
    /// the command after the unlock is done (its result goes to the computer
    /// only after this), the command ended some other way, or it did not
    /// come.
    Locked,
    /// A block of [`Command::CheckBlocks`], [`Command::EraseBlocks`] or
    /// [`Command::WriteBlocks`] (`first..first + count`) is done, and
    /// `result` goes to the computer.
    Block {
        kind: Kind,
        first: u32,
        count: u32,
        result: BlockResult,
    },
    /// So many blocks are unfinished now (rule 13). Comes before the next
    /// [`Event::Waiting`] when the number changed.
    Unfinished(u32),
}

/// The screen (or nothing).
pub trait Ui {
    fn event(&mut self, event: Event);
}

/// Why [`serve`] returned.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Finish {
    /// [`Command::Restart`] was answered: restart the calculator now, so that
    /// the program in the flash starts.
    Restart,
}

/// The memory [`serve`] works in. `block`, `page` and `reply` must be where
/// the DMA of both USB and the NAND reach them.
pub struct Buffers<'a> {
    /// One block and its trailer: [`Geometry::chunk`] bytes for the NAND in
    /// the [`Info`]. A read puts the block here to send it; a write receives
    /// the computer's block here and programs it from here.
    pub block: &'a mut [u8],
    /// One raw page ([`Geometry::raw_page`]). What was erased or written is
    /// read back here, never into `block`, and so are the bad-block marks.
    pub page: &'a mut [u8],
    /// Every header, [`Info`] and [`BlockResult`] is put together here: at
    /// least [`REPLY_LEN`] bytes, or [`serve`] panics.
    pub reply: &'a mut [u8],
    /// How often each block was erased in this session: one byte per block
    /// of the NAND, all 0 at the start.
    pub erases: &'a mut [u8],
    /// The blocks that an erase or write may have left half done, and those
    /// that the computer announced and has not written yet; one per block of
    /// the NAND, all false at the start: no [`Command::Restart`] while one is
    /// set, once something was erased (rule 13).
    pub unfinished: &'a mut [bool],
}

/// Answers commands. If `block`, `page`, `erases` or `unfinished` in
/// `buffers` are too small for the NAND in `info`, every command about
/// blocks is refused with [`Status::Internal`]. [`Info::unfinished`] is
/// counted anew for each answer; the one in `info` does not matter.
pub async fn serve<L: Link, N: RawNand, U: Ui>(
    link: &mut L,
    nand: &mut N,
    ui: &mut U,
    info: &Info,
    buffers: Buffers<'_>,
) -> Finish {
    assert!(
        buffers.reply.len() >= REPLY_LEN,
        "the reply buffer is too small"
    );
    let mut server = Server {
        link,
        nand,
        ui,
        info,
        buffers,
        unlocked: false,
        open: false,
        writes_off: false,
        changed: false,
    };
    let mut received = [0u8; COMMAND_LEN + 1];
    let mut shown = 0;
    loop {
        let unfinished = server.unfinished();
        if unfinished == 0 {
            server.changed = false;
        }
        if unfinished != shown {
            shown = unfinished;
            server.ui.event(Event::Unfinished(unfinished));
        }
        server.ui.event(Event::Waiting);
        let wait = server.wait();
        let length = server.link.receive(&mut received, wait).await;
        // An unlock covers the one command after it, and only if the link
        // held until then (rule 2).
        let armed = core::mem::take(&mut server.unlocked);
        let result = match length {
            Ok(length) => server.command(&received[..length], armed).await,
            Err(_) => Ok(None),
        };
        if !server.unlocked {
            server.lock();
        }
        match result {
            Ok(Some(finish)) => return finish,
            Ok(None) => {}
            Err(error) => server.ui.event(Event::LinkLost(error)),
        }
    }
}

struct Server<'a, L, N, U> {
    link: &'a mut L,
    nand: &'a mut N,
    ui: &'a mut U,
    info: &'a Info,
    buffers: Buffers<'a>,
    /// The next command may erase or write.
    unlocked: bool,
    /// [`Event::Unlocked`] was shown, and no [`Event::Locked`] since: the
    /// calculator can't be turned off.
    open: bool,
    /// Status bit 7 did not follow WP# once: nothing is erased or written
    /// any more until the helper restarts (rule 1).
    writes_off: bool,
    /// Something was erased since no block was unfinished. Until then, the
    /// flash is as it was before the blocks were announced, and they don't
    /// count.
    changed: bool,
}

impl<L: Link, N: RawNand, U: Ui> Server<'_, L, N, U> {
    /// Answers one command. `armed`: an unlock came right before it.
    async fn command(&mut self, bytes: &[u8], armed: bool) -> Result<Option<Finish>, LinkError> {
        let Ok(command) = Command::decode(bytes) else {
            self.refuse(Status::BadCommand).await?;
            return Ok(None);
        };
        match command {
            Command::Info => {
                let wait = self.wait();
                let info = Info {
                    unfinished: self.unfinished(),
                    ..*self.info
                };
                let reply = &mut self.buffers.reply[..REPLY_LEN];
                let header = Header {
                    status: Status::Ok,
                    length: INFO_LEN as u32,
                };
                reply[..HEADER_LEN].copy_from_slice(&header.encode());
                reply[HEADER_LEN..].copy_from_slice(&info.encode());
                self.link.send(reply, wait).await?;
                self.ui.event(Event::Info);
            }
            Command::ReadBlocks { first, count } => {
                let length = self.check(first, count).and_then(|()| {
                    let length = self.info.geometry.chunk() as u64 * u64::from(count);
                    u32::try_from(length).map_err(|_| Status::OutOfRange)
                });
                match length {
                    Ok(length) => {
                        self.header(Status::Ok, length).await?;
                        self.read_blocks(first, count).await?;
                    }
                    Err(status) => self.refuse(status).await?,
                }
            }
            // Rule 13, kept here too: a restart could start a half-written
            // program, and then only the tweezers lead to recovery mode.
            Command::Restart if self.unfinished() > 0 => {
                self.refuse(Status::Unfinished).await?;
            }
            Command::Restart => {
                self.header(Status::Ok, 0).await?;
                self.ui.event(Event::Restart);
                return Ok(Some(Finish::Restart));
            }
            Command::Unlock { soc_uid } => {
                if soc_uid == self.info.soc_uid() && self.may_write() {
                    self.header(Status::Ok, 0).await?;
                    self.unlocked = true;
                    self.open = true;
                    self.ui.event(Event::Unlocked);
                } else {
                    self.refuse(Status::Locked).await?;
                }
            }
            Command::CheckBlocks { first, count } => match self.check(first, count) {
                Ok(()) => {
                    self.header(Status::Ok, count * RESULT_LEN as u32).await?;
                    self.check_blocks(first, count).await?;
                }
                Err(status) => self.refuse(status).await?,
            },
            Command::EraseBlocks { first, count } => {
                match self.check_change(armed, first, count, false) {
                    Ok(()) => {
                        self.header(Status::Ok, count * RESULT_LEN as u32).await?;
                        self.erase_blocks(first, count).await?;
                    }
                    Err(status) => self.refuse(status).await?,
                }
            }
            Command::WriteBlocks { first, count, fcb } => {
                match self.check_change(armed, first, count, fcb) {
                    Ok(()) => {
                        self.header(Status::Ok, count * RESULT_LEN as u32).await?;
                        self.write_blocks(first, count, fcb).await?;
                    }
                    Err(status) => self.refuse(status).await?,
                }
            }
            Command::Announce { first, count } => match self.check(first, count) {
                Ok(()) => {
                    let blocks = first as usize..(first + count) as usize;
                    self.buffers.unfinished[blocks].fill(true);
                    self.header(Status::Ok, 0).await?;
                }
                Err(status) => self.refuse(status).await?,
            },
        }
        Ok(None)
    }

    /// How many blocks are unfinished (rule 13).
    fn unfinished(&self) -> u32 {
        if !self.changed {
            return 0;
        }
        let unfinished = self.buffers.unfinished.iter();
        unfinished.filter(|&&unfinished| unfinished).count() as u32
    }

    /// Whether the chip may be erased and written at all: it is set up, was
    /// ready after its reset, and its write protection has done nothing
    /// unexpected.
    fn may_write(&self) -> bool {
        self.info.nand_error == 0
            && self.info.geometry.is_known()
            && self.info.nand_status & STATUS_READY != 0
            && !self.writes_off
    }

    /// Whether status bit 7 followed WP# at the start: clear after the
    /// chip's reset, with WP# low. Then it must follow it on every erase and
    /// program too (rule 1).
    fn wp_works(&self) -> bool {
        self.info.nand_status & (STATUS_WRITABLE | STATUS_READY) == STATUS_READY
    }

    /// Why blocks `first..first + count` can't be read, checked, erased or
    /// written: no NAND, buffers too small, or not on the chip.
    fn check(&self, first: u32, count: u32) -> Result<(), Status> {
        let geometry = self.info.geometry;
        if self.info.nand_error != 0 || !geometry.is_known() {
            return Err(Status::NoNand);
        }
        let buffers = &self.buffers;
        if buffers.block.len() < geometry.chunk().max(geometry.write_chunk())
            || buffers.page.len() < geometry.raw_page()
            || buffers.erases.len() < geometry.blocks as usize
            || buffers.unfinished.len() < geometry.blocks as usize
        {
            return Err(Status::Internal);
        }
        let end = first.checked_add(count);
        if count == 0 || end.is_none_or(|end| end > geometry.blocks) {
            return Err(Status::OutOfRange);
        }
        Ok(())
    }

    /// Why blocks `first..first + count` can't be erased (`fcb` false) or
    /// written now.
    fn check_change(&self, armed: bool, first: u32, count: u32, fcb: bool) -> Result<(), Status> {
        if !armed {
            return Err(Status::Locked);
        }
        self.check(first, count)?;
        // Rule 5: the FCB blocks only with the flag, one at a time, and the
        // flag only for them.
        let reserved = if fcb {
            count != 1 || first >= FCB_BLOCKS
        } else {
            first < FCB_BLOCKS
        };
        if reserved {
            return Err(Status::Reserved);
        }
        if self.writes_off {
            return Err(Status::WriteProtect);
        }
        Ok(())
    }

    /// How long to wait for the computer now (rule 11).
    fn wait(&self) -> Wait {
        if self.open { Wait::Short } else { Wait::Long }
    }

    /// The unlock is over: the calculator can be turned off again.
    fn lock(&mut self) {
        if core::mem::take(&mut self.open) {
            self.ui.event(Event::Locked);
        }
    }

    async fn header(&mut self, status: Status, length: u32) -> Result<(), LinkError> {
        let wait = self.wait();
        let reply = &mut self.buffers.reply[..HEADER_LEN];
        reply.copy_from_slice(&Header { status, length }.encode());
        self.link.send(reply, wait).await
    }

    async fn refuse(&mut self, status: Status) -> Result<(), LinkError> {
        self.ui.event(Event::Refused(status));
        self.header(status, 0).await
    }

    async fn read_blocks(&mut self, first: u32, count: u32) -> Result<(), LinkError> {
        let geometry = self.info.geometry;
        let (raw_page, raw_block) = (geometry.raw_page(), geometry.raw_block());
        let wait = self.wait();
        let buffer = &mut self.buffers.block[..geometry.chunk()];
        for block in first..first + count {
            // The buffer still holds the block before, one that was just
            // written, or the zeros it started with. Every byte changes, and
            // none to 0xFF, so that a read that does nothing can neither
            // send any of that back as if the chip held it, nor pass for an
            // erased page (rule 10).
            turn_around(&mut buffer[..raw_block]);
            let mut status = 0;
            let mut crc = Crc32::new();
            for n in 0..geometry.pages_per_block {
                let page = &mut buffer[n as usize * raw_page..][..raw_page];
                if let Err(NandError(code)) = self
                    .nand
                    .read_page(block * geometry.pages_per_block + n, page)
                    .await
                {
                    page.fill(0xFF);
                    if status == 0 {
                        status = Trailer::read_error(n, code.max(1));
                    }
                }
                update_crc(&mut crc, page);
            }
            let trailer = Trailer {
                block,
                status,
                crc: crc.finish(),
            };
            buffer[raw_block..].copy_from_slice(&trailer.encode());
            self.link.send(buffer, wait).await?;
            if status != 0 {
                self.ui.event(Event::ReadError { block, status });
            }
            self.ui.event(Event::Read {
                block,
                first,
                count,
            });
        }
        Ok(())
    }

    /// A result with nothing found yet.
    fn result(&self, block: u32, status: Status) -> BlockResult {
        BlockResult {
            block,
            status,
            page: None,
            nand_status: 0,
            erases: self.buffers.erases[block as usize],
            marks: [0xFF; 2],
            bits: 0,
            crc: 0,
            error: 0,
        }
    }

    /// Shows the result for a block of the command on `first..first +
    /// count`, and sends it. `over`: it is the command's last one. Then no
    /// NAND work is left, and the helper is locked before the computer takes
    /// the result (rule 11).
    async fn send_result(
        &mut self,
        kind: Kind,
        first: u32,
        count: u32,
        result: BlockResult,
        over: bool,
    ) -> Result<(), LinkError> {
        self.ui.event(Event::Block {
            kind,
            first,
            count,
            result,
        });
        if over {
            self.lock();
        }
        let wait = self.wait();
        let reply = &mut self.buffers.reply[..RESULT_LEN];
        reply.copy_from_slice(&result.encode());
        self.link.send(reply, wait).await
    }

    async fn check_blocks(&mut self, first: u32, count: u32) -> Result<(), LinkError> {
        let end = first + count;
        for block in first..end {
            let result = self.marks(block).await;
            self.send_result(Kind::Check, first, count, result, block + 1 == end)
                .await?;
        }
        Ok(())
    }

    async fn erase_blocks(&mut self, first: u32, count: u32) -> Result<(), LinkError> {
        let end = first + count;
        for block in first..end {
            let mut result = self.marks(block).await;
            if result.status == Status::Ok && self.erase(&mut result, end).await {
                self.buffers.unfinished[block as usize] = false;
            }
            let over = result.status != Status::Ok || block + 1 == end;
            self.send_result(Kind::Erase, first, count, result, over)
                .await?;
            if over {
                break;
            }
        }
        Ok(())
    }

    async fn write_blocks(&mut self, first: u32, count: u32, fcb: bool) -> Result<(), LinkError> {
        let geometry = self.info.geometry;
        let flags = if fcb { u32::from(WRITE_FCB) } else { 0 };
        let end = first + count;
        for block in first..end {
            // The computer may send this block only now, after the result of
            // the one before (rule 8).
            let chunk = &mut self.buffers.block[..geometry.write_chunk()];
            let length = self.link.receive_block(chunk).await?;
            let result = match received(chunk, length, geometry, block, flags) {
                Some(trailer) => self.write_block(block, end, fcb, trailer.crc).await,
                None => self.result(block, Status::BadTransfer),
            };
            // Finished, even if its result can't be sent.
            if result.status == Status::Ok {
                self.buffers.unfinished[block as usize] = false;
            }
            let over = result.status != Status::Ok || block + 1 == end;
            self.send_result(Kind::Write, first, count, result, over)
                .await?;
            if over {
                break;
            }
        }
        Ok(())
    }

    /// Reads the bad-block marks of `block`: in pages 0 and 1 (rule 4).
    /// [`Status::MarkedBad`] if either is marked or can't be read.
    async fn marks(&mut self, block: u32) -> BlockResult {
        let geometry = self.info.geometry;
        let mut result = self.result(block, Status::Ok);
        for n in 0..2 {
            let page = &mut self.buffers.page[..geometry.raw_page()];
            // A read that does nothing leaves 0x00 at the mark: marked.
            page.fill(0);
            let at = block * geometry.pages_per_block + n;
            if let Err(NandError(code)) = self.nand.read_page(at, page).await {
                result.bits |= RESULT_UNREADABLE;
                if result.error == 0 {
                    result.error = code;
                }
                continue;
            }
            result.marks[n as usize] = mark(page, geometry.page_size as usize);
            if n == 0 && fcb_signature(page) {
                result.bits |= RESULT_FCB;
            }
        }
        if result.marked() {
            result.status = Status::MarkedBad;
        }
        result
    }

    /// Whether all pages of the block of `result` read 0xFF. If not,
    /// `result` says which page does not, and, if it could not be read, the
    /// driver's error code.
    async fn erased(&mut self, result: &mut BlockResult) -> bool {
        let geometry = self.info.geometry;
        for n in 0..geometry.pages_per_block {
            let page = &mut self.buffers.page[..geometry.raw_page()];
            let at = result.block * geometry.pages_per_block + n;
            if let Err(code) = reads_back(self.nand, at, page, None).await {
                result.page = Some(n as u16);
                result.error = code;
                return false;
            }
        }
        true
    }

    /// Erases the block of `result`, then checks that it reads 0xFF (rules
    /// 1, 6 and 10). `end`: the end of the command's blocks. Returns whether
    /// all went well; if not, `result` says why.
    async fn erase(&mut self, result: &mut BlockResult, end: u32) -> bool {
        let block = result.block;
        let erases = &mut self.buffers.erases[block as usize];
        if *erases >= MAX_ERASES {
            result.status = Status::TooManyErases;
            return false;
        }
        *erases += 1;
        result.erases = *erases;
        // From here on the flash changes: this block, the command's blocks
        // after it, and the announced ones are unfinished until each ends
        // well (rule 13).
        self.buffers.unfinished[block as usize..end as usize].fill(true);
        self.changed = true;
        let done = match self.nand.erase_block(block).await {
            Ok(done) => done,
            Err(NandError(code)) => {
                result.status = Status::Unknown;
                result.error = code;
                return false;
            }
        };
        result.nand_status = done.ready;
        let wp_works = self.wp_works();
        if let Err(status) = judge(done, wp_works, Status::EraseFailed, &mut self.writes_off) {
            result.status = status;
            return false;
        }
        if !self.erased(result).await {
            result.status = Status::VerifyFailed;
            return false;
        }
        true
    }

    /// Writes `block` from [`Buffers::block`], whose trailer passed with
    /// `crc` (rules 4-7 and 10). `end`: the end of the command's blocks.
    async fn write_block(&mut self, block: u32, end: u32, fcb: bool, crc: u32) -> BlockResult {
        let geometry = self.info.geometry;
        let raw_page = geometry.raw_page();
        // Rule 5: an FCB block gets an FCB in page 0, and nothing else.
        if fcb {
            let data = &self.buffers.block[..geometry.raw_block()];
            if !fcb_signature(&data[..raw_page]) || !erased(&data[raw_page..]) {
                return self.result(block, Status::Reserved);
            }
        }
        let mut result = self.marks(block).await;
        if fcb {
            // HP's FCB looks marked in page 0; a block the factory marked
            // has page 1 marked too, and no FCB in page 0.
            let hp_fcb = result.bits == RESULT_FCB && result.marks[1] == 0xFF;
            if hp_fcb {
                result.status = Status::Ok;
            } else if result.status == Status::Ok && !self.erased(&mut result).await {
                // Neither an FCB nor erased: nothing this helper knows.
                result.status = Status::Reserved;
            }
        }
        if result.status != Status::Ok || !self.erase(&mut result, end).await {
            return result;
        }

        let wp_works = self.wp_works();
        let first_page = block * geometry.pages_per_block;
        for n in 0..geometry.pages_per_block {
            let data = &self.buffers.block[n as usize * raw_page..][..raw_page];
            // Rule 7: an erased page stays erased, so that HP can still
            // add pages to a block it left half written.
            if erased(data) {
                continue;
            }
            let failure = match self.nand.program_page(first_page + n, data).await {
                Err(NandError(code)) => {
                    result.error = code;
                    // Not the status of the page before.
                    result.nand_status = 0;
                    Some(Status::Unknown)
                }
                Ok(done) => {
                    result.nand_status = done.ready;
                    judge(done, wp_works, Status::ProgramFailed, &mut self.writes_off).err()
                }
            };
            let failure = match failure {
                Some(status) => Some(status),
                None => {
                    let page = &mut self.buffers.page[..raw_page];
                    match reads_back(self.nand, first_page + n, page, Some(data)).await {
                        Ok(()) => None,
                        Err(code) => {
                            result.error = code;
                            Some(Status::VerifyFailed)
                        }
                    }
                }
            };
            if let Some(status) = failure {
                result.status = status;
                result.page = Some(n as u16);
                return result;
            }
        }

        // A program can disturb the pages before it: the whole block once
        // more, as the computer sent it.
        let mut back = Crc32::new();
        for n in 0..geometry.pages_per_block {
            let sent = &self.buffers.block[n as usize * raw_page..][..raw_page];
            let page = &mut self.buffers.page[..raw_page];
            // As in `reads_back`: a read that does nothing can't pass.
            for (byte, &want) in page.iter_mut().zip(sent) {
                *byte = !want;
            }
            if let Err(NandError(code)) = self.nand.read_page(first_page + n, page).await {
                result.status = Status::VerifyFailed;
                result.page = Some(n as u16);
                result.error = code;
                return result;
            }
            update_crc(&mut back, page);
        }
        let flags = if fcb { u32::from(WRITE_FCB) } else { 0 };
        result.crc = WriteTrailer::crc_of(back, block, flags);
        if result.crc != crc {
            result.status = Status::VerifyFailed;
        }
        result
    }
}

/// The trailer of a block from the computer, if the transfer is whole and
/// its trailer names `block` and `flags` and has the CRC of its pages
/// (rule 8).
fn received(
    chunk: &[u8],
    length: usize,
    geometry: Geometry,
    block: u32,
    flags: u32,
) -> Option<WriteTrailer> {
    if length != geometry.write_chunk() {
        return None;
    }
    let (pages, trailer) = chunk[..length].split_at(geometry.raw_block());
    let trailer = WriteTrailer::decode(trailer).ok()?;
    if trailer.block != block || trailer.flags != flags {
        return None;
    }
    let mut crc = Crc32::new();
    update_crc(&mut crc, pages);
    (WriteTrailer::crc_of(crc, block, flags) == trailer.crc).then_some(trailer)
}

/// How an erase or program went, from the chip's status bytes (rule 1).
/// `failed` is the status for a failure the chip reports.
fn judge(done: Done, wp_works: bool, failed: Status, writes_off: &mut bool) -> Result<(), Status> {
    // Bit 7 must follow WP#: set while it is high, clear once it is low.
    if wp_works && (done.ready & STATUS_WRITABLE == 0 || done.protected & STATUS_WRITABLE != 0) {
        *writes_off = true;
        return Err(Status::WriteProtect);
    }
    match done.ready & (STATUS_READY | STATUS_FAILED) {
        STATUS_READY => Ok(()),
        status if status == STATUS_READY | STATUS_FAILED => Err(failed),
        _ => Err(Status::Unknown),
    }
}

/// Reads `page` into `buf` and compares it with `expected` (all 0xFF for
/// `None`), and once more if it differs (rule 10). `buf` is filled with the
/// opposite first, so that a read that does nothing can't pass. If it
/// differs both times: the driver's error code if the second read failed,
/// else 0.
async fn reads_back<N: RawNand>(
    nand: &mut N,
    page: u32,
    buf: &mut [u8],
    expected: Option<&[u8]>,
) -> Result<(), u16> {
    let mut error = 0;
    for _ in 0..2 {
        match expected {
            Some(data) => {
                for (byte, &want) in buf.iter_mut().zip(data) {
                    *byte = !want;
                }
            }
            None => buf.fill(0),
        }
        error = match nand.read_page(page, buf).await {
            Ok(()) => {
                let same = match expected {
                    Some(data) => *buf == *data,
                    None => erased(buf),
                };
                if same {
                    return Ok(());
                }
                0
            }
            Err(NandError(code)) => code,
        };
    }
    Err(error)
}

/// Whether all bytes are 0xFF.
fn erased(data: &[u8]) -> bool {
    data.iter().all(|&byte| byte == 0xFF)
}

/// What [`turn_around`] makes of `byte`: never the same, never 0xFF.
const fn turned(byte: u8) -> u8 {
    if byte == 0 { 0x5A } else { !byte }
}

/// Changes every byte of `data`, and none to 0xFF ([`turned`]). As in
/// [`update_crc`], a piece at a time on the stack: `data` is uncached memory
/// on the calculator.
fn turn_around(data: &mut [u8]) {
    #[repr(align(8))]
    struct Piece([u8; 256]);
    let mut piece = Piece([0; 256]);
    for part in data.chunks_mut(piece.0.len()) {
        let copy = &mut piece.0[..part.len()];
        copy.copy_from_slice(part);
        for byte in copy.iter_mut() {
            *byte = turned(*byte);
        }
        part.copy_from_slice(copy);
    }
}

/// On the calculator the buffer is uncached memory, where reading byte by
/// byte is slow; copying a piece at a time to the stack lets the copy use
/// whole words.
fn update_crc(crc: &mut Crc32, data: &[u8]) {
    #[repr(align(8))]
    struct Piece([u8; 256]);
    let mut piece = Piece([0; 256]);
    for part in data.chunks(piece.0.len()) {
        let copy = &mut piece.0[..part.len()];
        copy.copy_from_slice(part);
        crc.update(copy);
    }
}

#[cfg(test)]
mod tests;
