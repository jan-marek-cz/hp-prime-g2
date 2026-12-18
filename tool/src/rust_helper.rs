//! The Rust helper: `prime`'s own program for the calculator (`../helper`),
//! in place of the helper Linux. Step 1, works on a real G2: it only reads.
//!
//! `prime` starts it from RAM through recovery mode, the way `prime flash`
//! starts a program. It then shows up on USB as a device of its own and
//! answers the commands of `prime_protocol`: which NAND it found, and the
//! NAND's blocks, raw (data and spare bytes in the order they are on the chip,
//! no ECC), each with a CRC-32. Here every page is turned into Linux's raw
//! view (`nand::LINUX`), so that a backup made this way holds the same bytes
//! as one made with the helper Linux.

use std::borrow::Cow;
use std::env;
use std::fs;
use std::path::Path;
use std::time::Duration;

use nusb::DeviceInfo;
use prime_protocol::{
    Command, Geometry as NandGeometry, HEADER_LEN, Header, INFO_LEN, Info, PID, Status, Trailer,
    VERSION, VID, crc32,
};

use crate::Result;
use crate::flash;
use crate::format::Geometry;
use crate::helper::work_dir;
use crate::nand::LINUX;
use crate::usb::{self, UsbLink};
use crate::uuu::{self, Mode};

/// The helper's boot image, built by `helper/build.sh` and kept with the
/// sources, like `mem32`.
pub const IMAGE: &[u8] = include_bytes!("../../helper/prime-helper.imx");
const IMAGE_NAME: &str = "prime-helper.imx";

/// From `uuu SDP: boot` until the helper is on USB. It sets up the screen
/// and the NAND first, about a second.
const START_TIMEOUT: Duration = Duration::from_secs(20);
/// For the answer to a command. The helper answers right away.
const REPLY_TIMEOUT: Duration = Duration::from_secs(5);
/// For each block: the helper reads its 64 pages, then sends them.
const BLOCK_TIMEOUT: Duration = Duration::from_secs(10);
/// What `Info` is read with: more than it needs, so that a newer helper's
/// longer answer still comes in whole and its version can be told.
const INFO_READ: usize = 4096;

/// The USB connection, as [`RustHelper`] uses it. A trait, so that the tests
/// can put the helper's own command loop (`prime_protocol::device::serve`)
/// behind it instead of a calculator.
pub trait Transport {
    /// Send one transfer (a command) to the helper.
    fn send(&mut self, data: &[u8]) -> Result<()>;

    /// The next transfer from the helper, at most `max` bytes. `max` is a
    /// multiple of 512 and larger than what is expected, so that the
    /// transfer ends with a short packet (see [`read_size`]). `ahead` says
    /// how many more transfers of the same size come right after this one:
    /// the USB side may ask for them already, so that the helper never waits.
    fn receive(&mut self, max: usize, ahead: usize, timeout: Duration) -> Result<Vec<u8>>;

    /// Drop whatever is queued for the current command, here and on the
    /// helper ([`prime_protocol::REQUEST_RESET`]), and start the connection
    /// over (on USB: both endpoints, data toggles included). The helper then
    /// waits for the next command.
    fn reset(&mut self) -> Result<()>;
}

/// What to read a transfer of `expected` bytes with: a multiple of 512, the
/// high-speed packet size, and larger than `expected`. Every transfer from
/// the helper ends with a short packet, a zero-length one if needed; with
/// room to spare, that packet ends this transfer and not the next one.
pub fn read_size(expected: usize) -> usize {
    (expected / 512 + 1) * 512
}

/// An error that says itself what to do next. Running the same command
/// again would not help, so `main` adds no advice of its own.
#[derive(Debug)]
pub struct Advice(pub String);

impl std::fmt::Display for Advice {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Advice {}

/// Where the helper that answers comes from: for the advice when it speaks
/// another protocol version.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Origin {
    /// It already ran on the calculator, started by an earlier `prime`.
    Running,
    /// This `prime` just started it, from the image described here (see
    /// [`image`]).
    Started(String),
}

/// The helper, running on the calculator, and what it found there.
pub struct RustHelper<T: Transport> {
    link: T,
    pub info: Info,
    /// The NAND's layout, as backups store it.
    pub geometry: Geometry,
}

impl<T: Transport> RustHelper<T> {
    /// Start a session: drop whatever an earlier run left half done, then
    /// ask the helper what it found. Fails unless it is a helper of this
    /// protocol version with a NAND `prime` can make a backup of. `origin`:
    /// who started the helper.
    pub fn connect(mut link: T, origin: &Origin) -> Result<RustHelper<T>> {
        link.reset()?;
        link.send(&Command::Info.encode())?;
        let reply = link.receive(INFO_READ, 0, REPLY_TIMEOUT)?;
        let header = reply_header(&reply, "asking the helper what it found")?;
        // Check the version before the lengths: another version may have
        // another `Info`.
        let mut body = reply[HEADER_LEN..].to_vec();
        body.resize(body.len().max(INFO_LEN), 0);
        let info = Info::decode(&body).map_err(|_| not_the_helper(&reply))?;
        if info.version != VERSION {
            return Err(other_version(info.version, origin).into());
        }
        if header.length as usize != INFO_LEN || reply.len() != HEADER_LEN + INFO_LEN {
            return Err(not_the_helper(&reply).into());
        }
        let geometry = geometry(&info)?;
        Ok(RustHelper {
            link,
            info,
            geometry,
        })
    }

    /// For the tests: act as if the NAND ended after `blocks` blocks, so that
    /// a whole copy takes a few blocks and not 512 MiB.
    #[cfg(test)]
    pub fn pretend_blocks(&mut self, blocks: u32) {
        self.info.geometry.blocks = blocks;
        self.geometry.blocks = blocks;
    }

    /// The chip's unique ID, as backups store it (as Linux prints it).
    pub fn soc_uid(&self) -> Option<String> {
        let uid = self.info.soc_uid();
        (uid != 0).then(|| format!("{uid:016X}"))
    }

    /// Notes for the backup header, in place of the helper Linux's kernel
    /// lines.
    pub fn notes(&self) -> Vec<(String, String)> {
        vec![
            (
                "helper".to_owned(),
                format!("prime-helper (Rust), protocol {VERSION}, raw reads without ECC"),
            ),
            ("nand-id".to_owned(), spaced_hex(&self.info.nand_id)),
        ]
    }

    /// Read `count` blocks from block `first` on. `each` gets every block in
    /// Linux's raw view, as `nanddump --noecc --oob` gives it, in order. Each
    /// block is checked: its number, the helper's status for its pages, and
    /// the CRC-32 of its raw pages.
    pub fn read_blocks(
        &mut self,
        first: u32,
        count: u32,
        mut each: impl FnMut(u32, Vec<u8>) -> Result<()>,
    ) -> Result<()> {
        let result = self.try_read_blocks(first, count, &mut each);
        if result.is_err() {
            // The helper may still be sending blocks: stop it, so that the
            // next command starts clean. The first error is the one to tell.
            let _ = self.link.reset();
        }
        result
    }

    fn try_read_blocks(
        &mut self,
        first: u32,
        count: u32,
        each: &mut impl FnMut(u32, Vec<u8>) -> Result<()>,
    ) -> Result<()> {
        let g = self.info.geometry;
        if count == 0 || first.checked_add(count).is_none_or(|end| end > g.blocks) {
            return Err(format!("internal: blocks {first}+{count} are not on the NAND").into());
        }
        let what = format!("reading blocks {first} to {}", first + count - 1);
        self.link
            .send(&Command::ReadBlocks { first, count }.encode())?;
        let reply = self.link.receive(read_size(HEADER_LEN), 0, REPLY_TIMEOUT)?;
        let header = reply_header(&reply, &what)?;
        if reply.len() != HEADER_LEN {
            return Err(format!(
                "{what}: the helper's answer has {} bytes, expected {HEADER_LEN}",
                reply.len()
            )
            .into());
        }
        let expected = g.chunk() as u64 * count as u64;
        if header.length as u64 != expected {
            return Err(format!(
                "{what}: the helper announced {} bytes, expected {expected}",
                header.length
            )
            .into());
        }
        let size = read_size(g.chunk());
        for (i, block) in (first..first + count).enumerate() {
            let ahead = (count - 1) as usize - i;
            let data = self
                .link
                .receive(size, ahead, BLOCK_TIMEOUT)
                .map_err(|e| format!("block {block}: {e}"))?;
            each(block, self.raw_view(block, &data)?)?;
        }
        Ok(())
    }

    /// Check the transfer of one block, and turn its pages into Linux's raw
    /// view.
    fn raw_view(&self, block: u32, data: &[u8]) -> Result<Vec<u8>> {
        let g = self.info.geometry;
        if data.len() != g.chunk() {
            return Err(format!(
                "block {block}: {} bytes came from the helper, expected {}",
                data.len(),
                g.chunk()
            )
            .into());
        }
        let (pages, trailer) = data.split_at(g.raw_block());
        let trailer = Trailer::decode(trailer)
            .map_err(|_| format!("block {block}: the helper's data has no trailer at its end"))?;
        if trailer.block != block {
            return Err(format!(
                "block {block}: the helper sent block {} instead",
                trailer.block
            )
            .into());
        }
        if let Some((page, code)) = trailer.failed_page() {
            return Err(format!(
                "block {block}, page {page} (page {} of the NAND) could not be read:\n\
                 the helper's NAND error {code}. The calculator's screen may say more.",
                block as u64 * g.pages_per_block as u64 + page as u64
            )
            .into());
        }
        if crc32(pages) != trailer.crc {
            return Err(format!(
                "block {block} was damaged on the way to the computer: its CRC-32 does not match"
            )
            .into());
        }
        let page_size = g.page_size as usize;
        let mut raw = Vec::with_capacity(pages.len());
        for page in pages.chunks(g.raw_page()) {
            raw.extend(LINUX.raw_from_physical(page, page_size));
        }
        Ok(raw)
    }

    /// Have the helper restart the calculator, so that the program in the
    /// flash starts (normally the HP system). It answers first.
    pub fn restart(mut self) -> Result<()> {
        self.link.send(&Command::Restart.encode())?;
        let reply = self.link.receive(read_size(HEADER_LEN), 0, REPLY_TIMEOUT)?;
        reply_header(&reply, "restarting the calculator")?;
        Ok(())
    }
}

/// The header at the start of a reply, if it says Ok.
fn reply_header(reply: &[u8], what: &str) -> Result<Header> {
    let header = Header::decode(reply).map_err(|_| format!("{what}: {}", not_the_helper(reply)))?;
    let why = match header.status {
        Status::Ok => return Ok(header),
        Status::BadCommand => "it did not understand the command".to_owned(),
        Status::OutOfRange => "the blocks are not on its NAND".to_owned(),
        Status::NoNand => "it could not set up the NAND".to_owned(),
        Status::Internal => "its buffer is too small for this NAND".to_owned(),
        Status::Other(n) => format!("status {n}"),
    };
    Err(format!("{what}: the helper refused: {why}").into())
}

fn not_the_helper(reply: &[u8]) -> String {
    format!(
        "the answer ({} bytes) is not one from prime's helper. The USB ID \
         {VID:04x}:{PID:04x} is shared by test devices: is another one plugged in?",
        reply.len()
    )
}

/// Why a helper of another protocol version can't be used, and what to do.
fn other_version(version: u16, origin: &Origin) -> Advice {
    Advice(match origin {
        Origin::Running => format!(
            "a different helper runs on the calculator: it speaks protocol {version}, this\n\
             prime speaks {VERSION}. Press RESET on the calculator's back, put it into\n\
             recovery mode again, and run the same command: then prime starts its\n\
             own helper."
        ),
        // Starting it again would not help.
        Origin::Started(from) => format!(
            "the helper prime started ({from}) speaks protocol {version}, but this\n\
             prime speaks {VERSION}: the two were built from different sources. Run\n\
             `helper/build.sh`, then `cargo install --path tool`, or point\n\
             PRIME_HELPER_IMAGE to a helper built from the same sources as prime.\n\
             Press RESET on the calculator's back for the HP firmware."
        ),
    })
}

/// The Prime G2's NAND, by the first four bytes of its ID: the Hynix
/// H27U4G8F2DTR that the helper Linux found. (The fifth byte is left out: it
/// is not certain.)
const PRIME_G2_NAND: [u8; 4] = [0xad, 0xdc, 0x90, 0x95];

/// The NAND's layout from what the helper found, if `prime` can make a
/// backup of this NAND.
///
/// Only of the Prime G2's own chip. `nand::LINUX`, the order in which the
/// helper Linux gives the bytes of a raw page, holds for it alone: Linux
/// picks that order (its ECC layout) by the chip's ECC requirement (NXP's
/// Linux 4.14, `common_nfc_set_geometry`). Another chip would get another
/// one, and a backup made here would not hold the bytes that the helper
/// Linux reads and writes, with nothing to show it. The layout has to be the
/// one the chip's ID gives, the number of blocks too: that is the size of
/// the backup.
fn geometry(info: &Info) -> Result<Geometry> {
    let id = spaced_hex(&info.nand_id);
    if info.nand_error != 0 {
        return Err(Advice(format!(
            "the helper could not set up the NAND: error code {} (NAND ID {id}).\n\
             The calculator's screen says more. Press RESET on its back for the HP firmware.",
            info.nand_error
        ))
        .into());
    }
    if info.nand_id[..4] != PRIME_G2_NAND {
        return Err(Advice(format!(
            "the calculator's NAND answers {id}, not ad dc 90 95 like the Prime G2's\n\
             Hynix H27U4G8F2DTR. prime knows in which order the helper Linux gives the\n\
             bytes of a raw page only for that chip, so with this one a backup made with\n\
             the Rust helper could differ from one made with the helper Linux. Nothing\n\
             was read. Press RESET on the calculator's back, then use `prime backup`\n\
             without --rust."
        ))
        .into());
    }
    let g = info.geometry;
    if NandGeometry::from_id(&info.nand_id) != Some(g) {
        return Err(Advice(format!(
            "the helper reports a NAND layout that does not fit its chip (ID {id}):\n\
             {g:?}. Nothing was read. Press RESET on the calculator's back."
        ))
        .into());
    }
    Ok(Geometry {
        page_size: g.page_size,
        oob_size: g.oob_size,
        block_size: g.page_size * g.pages_per_block,
        blocks: g.blocks,
    })
}

/// "ad dc 90 95"
pub fn spaced_hex(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<Vec<_>>()
        .join(" ")
}

/// The boot image to start: `$PRIME_HELPER_IMAGE`, an ELF file or an `.imx`
/// boot image (to try a helper out without reinstalling `prime`), or the one
/// built into `prime`. Also says where it is from.
fn image() -> Result<(Cow<'static, [u8]>, String)> {
    let Some(path) = env::var_os("PRIME_HELPER_IMAGE") else {
        return Ok((Cow::Borrowed(IMAGE), "the one built into prime".to_owned()));
    };
    let path = Path::new(&path);
    let bytes =
        fs::read(path).map_err(|e| format!("PRIME_HELPER_IMAGE: {}: {e}", path.display()))?;
    let image = if bytes.starts_with(b"\x7fELF") {
        flash::elf_to_image(&bytes)?
    } else if bytes.starts_with(&flash::IVT_HEADER) {
        bytes
    } else {
        return Err(format!(
            "PRIME_HELPER_IMAGE: {} is neither a boot image nor an ELF file",
            path.display()
        )
        .into());
    };
    Ok((Cow::Owned(image), path.display().to_string()))
}

/// Start the helper on the calculator (needs recovery mode), or use the one
/// that already runs there, and ask it what it found.
pub fn start() -> Result<RustHelper<UsbLink>> {
    let (device, origin) = match usb::find()? {
        Some(device) => {
            println!("\nThe Rust helper already runs on the calculator, using it ...");
            (device, Origin::Running)
        }
        None if uuu::connected().contains(&Mode::Helper) => {
            return Err(HELPER_LINUX_RUNS.into());
        }
        None => boot()?,
    };
    let helper = RustHelper::connect(usb::open(&device)?, &origin)?;
    let g = helper.info.geometry;
    println!(
        "The helper found the NAND: ID {}, {} blocks of {} pages of {} + {} bytes.\n\
         Chip ID {}.",
        spaced_hex(&helper.info.nand_id[..4]),
        g.blocks,
        g.pages_per_block,
        g.page_size,
        g.oob_size,
        helper.soc_uid().as_deref().unwrap_or("unknown"),
    );
    Ok(helper)
}

/// Start the helper from RAM, like `prime flash` starts a program, and wait
/// for it on USB.
fn boot() -> Result<(DeviceInfo, Origin)> {
    let (image, from) = image()?;
    let dir = work_dir()?;
    fs::write(dir.join(IMAGE_NAME), &image)?;
    // A device of someone else's on the shared USB ID, or a helper whose
    // name the system could not read: either is left alone.
    if let Some(note) = usb::strangers_note() {
        println!("\n{note}");
    }
    println!("\nStarting the Rust helper on the calculator ({from}) ...");
    uuu::run(&dir, &["SDP:", "boot", "-f", IMAGE_NAME])?;
    println!("Waiting for the helper on USB ...");
    let hint = if cfg!(target_os = "macos") {
        "If macOS asks whether to allow the accessory to connect, click Allow."
    } else {
        ""
    };
    let Some(device) = usb::wait_for(START_TIMEOUT, hint)? else {
        let mut message = format!(
            "the helper did not show up on USB within {} s. Look at the calculator's\n\
             screen: the helper says there what it is doing, or what went wrong.\n\
             On macOS, a dialog may ask whether to allow the accessory: click Allow,\n\
             then run the same command again, it uses the helper that runs.\n\
             Otherwise press RESET on the calculator's back for the HP firmware.",
            START_TIMEOUT.as_secs()
        );
        if let Some(note) = usb::strangers_note() {
            message = format!("{message}\n{note}");
        }
        return Err(message.into());
    };
    Ok((device, Origin::Started(from)))
}

const HELPER_LINUX_RUNS: &str = "\
the helper Linux runs on the calculator, not the Rust helper. Press RESET on
its back, put it into recovery mode again, and run the same command.";

/// For the start of a command, like `session::IF_STUCK`.
pub const IF_STUCK: &str = "\
If uuu waits for the calculator, check the USB cable and recovery mode.
The Rust helper needs no sudo itself; on Linux it needs a udev rule
(README.md, \"Backup with the Rust helper\").";

/// After an error: what to do next.
pub const AFTER_ERROR: &str = "\
If the Rust helper still runs on the calculator (its screen says so), the
same command uses it again. Or press RESET on its back for the HP firmware.";

/// A helper on a thread for the tests: the real command loop from
/// `prime_protocol`, a NAND in memory, and a [`Transport`] to it.
#[cfg(test)]
pub mod testing {
    use std::collections::VecDeque;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::mpsc::{self, Receiver, Sender, SyncSender};
    use std::task::{Context, Poll, Waker};
    use std::thread::{self, JoinHandle};
    use std::time::Duration;

    use prime_protocol::Info;
    use prime_protocol::device::{Event, Finish, Link, LinkError, NandError, RawNand, Ui, serve};

    use super::Transport;
    use crate::Result;

    enum ToHelper {
        Command(Vec<u8>),
        Reset,
    }

    /// The computer's end. A reset counts up `epoch`; what the helper sent
    /// for an earlier epoch is dropped, as the helper flushes its endpoint.
    pub struct TestLink {
        to_helper: Sender<ToHelper>,
        from_helper: Receiver<(u64, Vec<u8>)>,
        epoch: Arc<AtomicU64>,
        /// Flip a bit in this transfer from the helper (counted from 0):
        /// damage on the way.
        pub damage: Option<usize>,
        received: usize,
    }

    impl Transport for TestLink {
        fn send(&mut self, data: &[u8]) -> Result<()> {
            self.to_helper
                .send(ToHelper::Command(data.to_vec()))
                .map_err(|_| "the helper is gone".into())
        }

        fn receive(&mut self, max: usize, _ahead: usize, timeout: Duration) -> Result<Vec<u8>> {
            assert!(
                max > 0 && max.is_multiple_of(512),
                "not whole packets: {max}"
            );
            loop {
                let (epoch, mut data) = self
                    .from_helper
                    .recv_timeout(timeout)
                    .map_err(|_| "no answer from the helper")?;
                if epoch != self.epoch.load(Ordering::SeqCst) {
                    continue;
                }
                assert!(
                    data.len() < max,
                    "{} bytes need more than {max}",
                    data.len()
                );
                if self.damage == Some(self.received) {
                    let at = data.len() / 3;
                    data[at] ^= 0x10;
                }
                self.received += 1;
                return Ok(data);
            }
        }

        fn reset(&mut self) -> Result<()> {
            self.epoch.fetch_add(1, Ordering::SeqCst);
            self.to_helper
                .send(ToHelper::Reset)
                .map_err(|_| "the helper is gone".into())
        }
    }

    /// The helper's end.
    struct HelperLink {
        from_computer: Receiver<ToHelper>,
        to_computer: SyncSender<(u64, Vec<u8>)>,
        epoch: Arc<AtomicU64>,
        /// The epoch the current command came in.
        current: u64,
    }

    impl Link for HelperLink {
        async fn receive(&mut self, buf: &mut [u8]) -> std::result::Result<usize, LinkError> {
            match self.from_computer.recv() {
                Ok(ToHelper::Command(data)) => {
                    self.current = self.epoch.load(Ordering::SeqCst);
                    let n = data.len().min(buf.len());
                    buf[..n].copy_from_slice(&data[..n]);
                    Ok(n)
                }
                Ok(ToHelper::Reset) => Err(LinkError::Reset),
                // The test is over: wait here until the process ends.
                Err(_) => loop {
                    thread::park();
                },
            }
        }

        async fn send(&mut self, data: &[u8]) -> std::result::Result<(), LinkError> {
            if self.epoch.load(Ordering::SeqCst) != self.current {
                return Err(LinkError::Reset);
            }
            self.to_computer
                .send((self.current, data.to_vec()))
                .map_err(|_| LinkError::Disconnected)
        }
    }

    /// Physical pages in memory; `fail` = (page, code) can't be read.
    struct Nand {
        physical: Vec<u8>,
        fail: Option<(u32, u16)>,
    }

    impl RawNand for Nand {
        async fn read_page(
            &mut self,
            page: u32,
            buf: &mut [u8],
        ) -> std::result::Result<(), NandError> {
            if let Some((bad, code)) = self.fail
                && bad == page
            {
                return Err(NandError(code));
            }
            let at = page as usize * buf.len();
            buf.copy_from_slice(&self.physical[at..at + buf.len()]);
            Ok(())
        }
    }

    struct NoScreen;

    impl Ui for NoScreen {
        fn event(&mut self, _: Event) {}
    }

    /// Polls until done; the fakes above block instead of waiting.
    fn block_on<F: Future>(future: F) -> F::Output {
        let mut future = std::pin::pin!(future);
        let mut context = Context::from_waker(Waker::noop());
        loop {
            if let Poll::Ready(output) = future.as_mut().poll(&mut context) {
                return output;
            }
            thread::yield_now();
        }
    }

    /// Start a helper with `info` and the NAND's `physical` pages. Joining
    /// the thread gives how `serve` ended.
    pub fn calculator(
        info: Info,
        physical: Vec<u8>,
        fail: Option<(u32, u16)>,
    ) -> (TestLink, JoinHandle<Finish>) {
        let (to_helper, from_computer) = mpsc::channel();
        // Room for two transfers, like the helper's buffers on USB.
        let (to_computer, from_helper) = mpsc::sync_channel(2);
        let epoch = Arc::new(AtomicU64::new(0));
        let mut link = HelperLink {
            from_computer,
            to_computer,
            epoch: epoch.clone(),
            current: 0,
        };
        let thread = thread::spawn(move || {
            let mut nand = Nand { physical, fail };
            let size = info
                .geometry
                .chunk()
                .max(prime_protocol::HEADER_LEN + prime_protocol::INFO_LEN);
            let mut buffer = vec![0; size];
            block_on(serve(
                &mut link,
                &mut nand,
                &mut NoScreen,
                &info,
                &mut buffer,
            ))
        });
        let link = TestLink {
            to_helper,
            from_helper,
            epoch,
            damage: None,
            received: 0,
        };
        (link, thread)
    }

    /// Replies from a list, for answers no helper would give. Keeps the
    /// commands and counts the resets.
    #[derive(Default)]
    pub struct Scripted {
        pub replies: VecDeque<Vec<u8>>,
        pub sent: Vec<Vec<u8>>,
        pub resets: usize,
    }

    impl Scripted {
        pub fn new(replies: impl IntoIterator<Item = Vec<u8>>) -> Scripted {
            Scripted {
                replies: replies.into_iter().collect(),
                ..Scripted::default()
            }
        }
    }

    impl Transport for Scripted {
        fn send(&mut self, data: &[u8]) -> Result<()> {
            self.sent.push(data.to_vec());
            Ok(())
        }

        fn receive(&mut self, max: usize, _: usize, _: Duration) -> Result<Vec<u8>> {
            let reply = self.replies.pop_front().ok_or("no answer")?;
            // USB would not have ended the transfer there.
            assert!(
                reply.len() < max,
                "{} bytes need more than {max}",
                reply.len()
            );
            Ok(reply)
        }

        fn reset(&mut self) -> Result<()> {
            self.resets += 1;
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use prime_protocol::device::Finish;

    use super::testing::{Scripted, calculator};
    use super::*;
    use crate::usb::PRODUCT;

    fn noise(len: usize, seed: u32) -> Vec<u8> {
        let mut x = seed;
        (0..len)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                x as u8
            })
            .collect()
    }

    /// What the helper reports on a Prime G2: its Hynix chip, 4096 blocks.
    fn info() -> Info {
        Info {
            version: VERSION,
            nand_id: [0xad, 0xdc, 0x90, 0x95, 0x56, 0, 0, 0],
            geometry: NandGeometry {
                page_size: 2048,
                oob_size: 64,
                pages_per_block: 64,
                blocks: 4096,
            },
            nand_status: 0x60,
            ocotp_cfg0: 0x89AB_CDEF,
            ocotp_cfg1: 0x0123_4567,
            ..Info::default()
        }
    }

    /// The physical pages of the first `blocks` blocks: the tests read no
    /// others.
    fn physical(blocks: u32) -> Vec<u8> {
        noise(blocks as usize * 64 * 2112, 5)
    }

    fn connect<T: Transport>(link: T) -> Result<RustHelper<T>> {
        RustHelper::connect(link, &Origin::Running)
    }

    #[test]
    fn read_sizes() {
        for expected in [16, 80, 511, 512, 2112, 135_184, 135_168] {
            let size = read_size(expected);
            assert!(size > expected && size.is_multiple_of(512) && size - expected <= 512);
        }
        assert_eq!(read_size(135_184), 135_680);
    }

    #[test]
    fn info_and_restart() {
        let (link, thread) = calculator(info(), physical(4), None);
        let helper = connect(link).unwrap();
        assert_eq!(helper.info, info());
        assert_eq!(
            helper.geometry,
            Geometry {
                page_size: 2048,
                oob_size: 64,
                block_size: 128 * 1024,
                blocks: 4096
            }
        );
        assert_eq!(helper.soc_uid().as_deref(), Some("0123456789ABCDEF"));
        assert_eq!(helper.notes()[1].1, "ad dc 90 95 56 00 00 00");
        helper.restart().unwrap();
        assert_eq!(thread.join().unwrap(), Finish::Restart);
    }

    #[test]
    fn blocks_in_linux_raw_view() {
        let physical = physical(4);
        let (link, thread) = calculator(info(), physical.clone(), None);
        let mut helper = connect(link).unwrap();
        let mut seen = Vec::new();
        helper
            .read_blocks(1, 3, |block, raw| {
                for (n, page) in raw.chunks(2112).enumerate() {
                    let at = (block as usize * 64 + n) * 2112;
                    assert!(LINUX.physical_from_raw(page, 2048) == physical[at..at + 2112]);
                }
                seen.push(block);
                Ok(())
            })
            .unwrap();
        assert_eq!(seen, [1, 2, 3]);
        let e = helper.read_blocks(4095, 2, |_, _| Ok(())).unwrap_err();
        assert!(e.to_string().contains("not on the NAND"), "{e}");
        helper.restart().unwrap();
        assert_eq!(thread.join().unwrap(), Finish::Restart);
    }

    #[test]
    fn page_that_fails() {
        // Page 5 of block 2.
        let (link, thread) = calculator(info(), physical(4), Some((2 * 64 + 5, 7)));
        let mut helper = connect(link).unwrap();
        let mut seen = Vec::new();
        let e = helper
            .read_blocks(0, 4, |block, _| {
                seen.push(block);
                Ok(())
            })
            .unwrap_err()
            .to_string();
        assert!(e.contains("block 2, page 5 (page 133 of the NAND)"), "{e}");
        assert!(e.contains("NAND error 7"), "{e}");
        assert_eq!(seen, [0, 1]);
        // The helper was reset in the middle of the read: the next command
        // gets its own answer.
        helper.read_blocks(3, 1, |_, _| Ok(())).unwrap();
        helper.restart().unwrap();
        assert_eq!(thread.join().unwrap(), Finish::Restart);
    }

    #[test]
    fn damaged_on_the_way() {
        let (mut link, thread) = calculator(info(), physical(4), None);
        // Info, the read's header, blocks 0 and 1: block 1 is damaged.
        link.damage = Some(3);
        let mut helper = connect(link).unwrap();
        let e = helper
            .read_blocks(0, 4, |_, _| Ok(()))
            .unwrap_err()
            .to_string();
        assert!(e.contains("block 1 was damaged on the way"), "{e}");
        helper.read_blocks(0, 4, |_, _| Ok(())).unwrap();
        helper.restart().unwrap();
        assert_eq!(thread.join().unwrap(), Finish::Restart);
    }

    /// The error `connect` gives for what a helper reports, and whether it
    /// says itself what to do.
    fn refusal(info: Info, origin: Origin) -> (String, bool) {
        let (link, _thread) = calculator(info, Vec::new(), None);
        match RustHelper::connect(link, &origin) {
            Ok(_) => panic!("accepted"),
            Err(e) => (e.to_string(), e.is::<Advice>()),
        }
    }

    #[test]
    fn other_versions() {
        let newer = Info {
            version: VERSION + 1,
            ..info()
        };
        let (e, advice) = refusal(newer, Origin::Running);
        assert!(
            e.contains("a different helper runs") && e.contains("Press RESET"),
            "{e}"
        );
        assert!(e.contains(&format!("protocol {}", VERSION + 1)), "{e}");
        assert!(advice);
        // prime's own helper: starting it again would not help.
        let own = Origin::Started("the one built into prime".to_owned());
        let (e, advice) = refusal(newer, own);
        assert!(
            e.contains("(the one built into prime) speaks protocol"),
            "{e}"
        );
        assert!(
            e.contains("helper/build.sh") && !e.contains("run the same command"),
            "{e}"
        );
        assert!(advice);
    }

    /// Only the Prime G2's own chip: for another one, the helper Linux would
    /// put the bytes of a raw page in another order.
    #[test]
    fn other_nands() {
        // Micron's chip of the same size and layout asks for 4-bit ECC, so
        // Linux would use BCH4 there, where it uses BCH2 on the Hynix chip.
        let micron = Info {
            nand_id: [0x2c, 0xdc, 0x90, 0x95, 0x56, 0, 0, 0],
            ..info()
        };
        assert_eq!(
            NandGeometry::from_id(&micron.nand_id),
            Some(micron.geometry)
        );
        let (e, advice) = refusal(micron, Origin::Running);
        assert!(
            e.contains("answers 2c dc 90 95 56 00 00 00, not ad dc 90 95"),
            "{e}"
        );
        assert!(e.contains("without --rust") && advice, "{e}");

        let unknown = Info {
            nand_id: [0xec, 0xd3, 0x51, 0x95, 0, 0, 0, 0],
            geometry: NandGeometry::default(),
            ..info()
        };
        let (e, _) = refusal(unknown, Origin::Running);
        assert!(e.contains("answers ec d3 51 95"), "{e}");

        // The right chip, with a layout that does not fit it.
        for geometry in [
            NandGeometry {
                blocks: 4,
                ..info().geometry
            },
            NandGeometry {
                page_size: 2000,
                ..info().geometry
            },
            NandGeometry::default(),
        ] {
            let (e, advice) = refusal(Info { geometry, ..info() }, Origin::Running);
            assert!(e.contains("does not fit its chip (ID ad dc 90 95"), "{e}");
            assert!(advice);
        }

        let broken = Info {
            nand_error: 3,
            geometry: NandGeometry::default(),
            ..info()
        };
        let (e, advice) = refusal(broken, Origin::Running);
        assert!(
            e.contains("error code 3") && e.contains("screen") && advice,
            "{e}"
        );
    }

    /// The helper's answer to `Info`.
    fn info_reply(info: &Info) -> Vec<u8> {
        let mut reply = header(INFO_LEN);
        reply.extend_from_slice(&info.encode());
        reply
    }

    fn header(length: usize) -> Vec<u8> {
        Header {
            status: Status::Ok,
            length: length as u32,
        }
        .encode()
        .to_vec()
    }

    /// The transfer of block `block`: made-up pages and their trailer.
    fn block_transfer(block: u32) -> Vec<u8> {
        let mut data = noise(64 * 2112, block + 1);
        let crc = crc32(&data);
        data.extend_from_slice(
            &Trailer {
                block,
                status: 0,
                crc,
            }
            .encode(),
        );
        data
    }

    #[test]
    fn not_the_helper() {
        let answer = |reply: Vec<u8>| -> String {
            match connect(Scripted::new([reply])) {
                Ok(_) => panic!("accepted"),
                Err(e) => e.to_string(),
            }
        };
        assert!(answer(b"hello".to_vec()).contains("not one from prime's helper"));
        let refused = Header {
            status: Status::BadCommand,
            length: 0,
        }
        .encode();
        assert!(answer(refused.to_vec()).contains("did not understand"));
        // An Info cut short.
        let mut reply = info_reply(&info());
        reply.truncate(HEADER_LEN + 40);
        assert!(answer(reply).contains("not one from prime's helper"));
    }

    /// Answers to a read that no helper should give. Each error resets the
    /// connection, so that the next command starts clean.
    #[test]
    fn wrong_answers_to_a_read() {
        let chunk = info().geometry.chunk();
        let good = block_transfer(7);
        let mut helper = connect(Scripted::new([
            info_reply(&info()),
            header(chunk),
            good.clone(),
        ]))
        .unwrap();
        helper
            .read_blocks(7, 1, |block, raw| {
                assert_eq!(block, 7);
                assert!(raw[..2112] == LINUX.raw_from_physical(&good[..2112], 2048)[..]);
                Ok(())
            })
            .unwrap();
        assert_eq!(helper.link.resets, 1, "only at the start");

        let read = |answers: Vec<Vec<u8>>| -> String {
            let mut replies = vec![info_reply(&info())];
            replies.extend(answers);
            let mut helper = connect(Scripted::new(replies)).unwrap();
            let e = helper.read_blocks(7, 1, |_, _| Ok(())).unwrap_err();
            let read = Command::ReadBlocks { first: 7, count: 1 }.encode();
            assert_eq!(helper.link.sent[1], read);
            assert_eq!(helper.link.resets, 2, "at the start and after the error");
            e.to_string()
        };
        let e = read(vec![header(2 * chunk), good.clone()]);
        let announced = format!("announced {} bytes, expected {chunk}", 2 * chunk);
        assert!(e.contains(&announced), "{e}");
        let mut longer = header(chunk);
        longer.extend_from_slice(&[0; 16]);
        let e = read(vec![longer, good.clone()]);
        assert!(e.contains("answer has 32 bytes, expected 16"), "{e}");
        let e = read(vec![header(chunk), good[1..].to_vec()]);
        let short = format!("block 7: {} bytes came from the helper", chunk - 1);
        assert!(e.contains(&short), "{e}");
        let e = read(vec![header(chunk), block_transfer(8)]);
        assert!(
            e.contains("block 7: the helper sent block 8 instead"),
            "{e}"
        );
        let mut no_magic = good.clone();
        no_magic[chunk - 16] ^= 1;
        let e = read(vec![header(chunk), no_magic]);
        assert!(
            e.contains("block 7: the helper's data has no trailer"),
            "{e}"
        );
        let e = read(vec![header(chunk)]);
        assert!(e.contains("block 7: no answer"), "{e}");
    }

    /// The image built into `prime` is a boot image of the helper: it starts
    /// with the IVT (header tag 0xD1, length 0x0020, version 0x40), the rest
    /// of its header is as the boot ROM wants it, and it calls itself on USB
    /// what `prime` looks for. Its protocol version only shows when it runs;
    /// `connect` checks it.
    #[test]
    fn embedded_image() {
        assert_eq!(IMAGE[..4], [0xD1, 0x00, 0x20, 0x40]);
        assert_eq!(IMAGE[..4], flash::IVT_HEADER);
        assert!(IMAGE.len() < 1 << 20, "{} bytes", IMAGE.len());
        crate::nand::firmware_image(IMAGE).unwrap();
        assert!(
            IMAGE
                .windows(PRODUCT.len())
                .any(|w| w == PRODUCT.as_bytes()),
            "helper/prime-helper.imx does not call itself \"{PRODUCT}\": run helper/build.sh"
        );
    }
}
