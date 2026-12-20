//! The USB device on the USB OTG1 controller, a ChipIdea core: a small
//! driver of its own that polls, without interrupts (research report usb.md).
//! Whenever [`Link::receive`], [`Link::receive_block`] or [`Link::send`]
//! waits, it looks at the controller: bus resets, the speed, a pulled
//! cable, the control endpoint (enumeration and the vendor reset request),
//! and the bulk transfer it waits for. Between those calls nothing is
//! looked at: while the helper erases or writes a block, a request from the
//! computer waits. What happens shows on the screen's USB row, problems on its
//! error row.
//!
//! - `bringup`: taking the controller over from the boot ROM, stopping it;
//! - `queue`: the queue heads, transfer descriptors and buffers of its DMA;
//! - `chain`: how a long transfer is cut into transfer descriptors;
//! - `requests`: SETUP packets and the descriptors;
//! - `registers`: addresses and bits.

mod bringup;
mod chain;
mod queue;
mod registers;
mod requests;

use core::sync::atomic::{AtomicBool, Ordering};

use embassy_futures::yield_now;
use embassy_time::{Duration, Instant, Timer};
use prime_protocol::device::{Link, LinkError, Wait};
use prime_protocol::{EP_IN, EP_OUT};

use crate::regs;
use crate::screen::{Row, show};
use queue::Queue;
use registers::*;
use requests::{
    CONTROL_BYTES, CONTROL_PACKET, FULL_SPEED_PACKET, HIGH_SPEED_PACKET, Request, Setup,
};

/// Why the controller could not be set up; shown on the screen.
#[derive(Clone, Copy, Debug)]
pub struct UsbError(pub &'static str);

/// How long the computer sees no device between the boot ROM's and ours, so
/// that it surely notices the change (usb.md: 200 ms at least).
const DETACHED: Duration = Duration::from_millis(300);
/// For the PHY's clock to settle after it powered up.
const PHY_SETTLE: Duration = Duration::from_millis(1);
/// VBUS has to be gone this long before the cable counts as pulled.
const VBUS_DEBOUNCE: Duration = Duration::from_millis(50);
/// Without a bus reset this long after attaching, the screen says so.
const NO_HOST: Duration = Duration::from_secs(5);
/// For primes in flight to end after a bus reset.
const PRIME_IDLE_LIMIT: Duration = Duration::from_millis(10);
/// How often the SETUP packet is copied while new ones keep overwriting it.
const SETUP_TRIES: usize = 16;
/// A transfer to the bulk OUT endpoint ends with a short packet (one of zero
/// bytes if needed), or, if the computer sends none, on a whole packet. The
/// computer sends a transfer's packets back to back, as fast as the endpoint
/// takes them, and the next command only after the reply to this one. So
/// after a whole packet, the transfer is over at the next short packet, or
/// when no packet came for this long.
const TRANSFER_GAP: Duration = Duration::from_millis(100);
/// How long the helper waits for the computer while it is unlocked for
/// writing: for the command after the unlock, for a block of a write, and
/// for the computer to take a result ([`Wait::Short`], `PLAN.md` rule 11).
/// The computer does each right after the step before, and gives up itself
/// sooner (2 s for a block, `SEND_TIMEOUT` in `tool/src/usb.rs`). After this
/// the command ends, so that the helper locks again and Shift+On works again.
const COMPUTER_WAIT: Duration = Duration::from_secs(10);

/// There is one controller, so one `Usb`.
static TAKEN: AtomicBool = AtomicBool::new(false);

/// USB registers before the helper touches them (what the boot ROM left),
/// for the screen: name and value.
pub fn snapshot() -> [(&'static str, u32); 8] {
    let ccgr6 = regs::read(CCGR6);
    let phy = ("PHY_CTRL", regs::read(PHY_CTRL));
    let pll = ("PLL3", regs::read(PLL_USB1));
    // Without its clock the controller may not answer at all: then the gate
    // is shown instead. (The empty names are left out.)
    if ccgr6 & USBOH3 == 0 {
        return [
            ("CCGR6", ccgr6),
            phy,
            pll,
            ("", 0),
            ("", 0),
            ("", 0),
            ("", 0),
            ("", 0),
        ];
    }
    [
        ("USBCMD", regs::read(USBCMD)),
        ("USBSTS", regs::read(USBSTS)),
        ("USBMODE", regs::read(USBMODE)),
        ("PORTSC1", regs::read(PORTSC1)),
        ("OTGSC", regs::read(OTGSC)),
        ("DEVADDR", regs::read(DEVICEADDR)),
        phy,
        pll,
    ]
}

/// Spins until `done` says so, at most `limit`: for the hardware, which
/// answers within microseconds. False if it did not.
fn wait_until(limit: Duration, mut done: impl FnMut() -> bool) -> bool {
    let start = Instant::now();
    loop {
        if done() {
            return true;
        }
        if start.elapsed() >= limit {
            return done();
        }
    }
}

/// Where the control transfer on endpoint 0 is.
#[derive(Clone, Copy)]
enum Control {
    Idle,
    /// A reply in this many dTDs is primed on endpoint 0 IN.
    DataIn(usize),
    /// After the reply: the computer's zero-length status packet is primed
    /// on endpoint 0 OUT.
    StatusOut,
    /// Our zero-length status packet for a request without data is primed
    /// on endpoint 0 IN; with the new address after SET_ADDRESS.
    StatusIn(Option<u8>),
}

/// What a SETUP packet gets.
enum Answer {
    /// The first bytes of the control buffer.
    Data(usize),
    /// Only the status stage.
    Status,
    /// The status stage of SET_ADDRESS.
    Address(u8),
    Stall,
}

/// Whether VBUS is there: the cable is plugged into a computer. There are
/// two sensors, the controller's B-session valid and the analog part's VBUS
/// comparator. Neither is proven on the Prime G2, so a sensor counts only
/// once it saw VBUS (in case it is not wired up), and both stop counting
/// when the computer talks to us while they say that it can't. Without a
/// sensor that counts, VBUS is always there.
struct Vbus {
    session_seen: bool,
    valid_seen: bool,
    wrong: bool,
    present: bool,
    absent_since: Option<Instant>,
}

impl Vbus {
    fn new() -> Vbus {
        let mut vbus = Vbus {
            session_seen: false,
            valid_seen: false,
            wrong: false,
            present: true,
            absent_since: None,
        };
        vbus.sensed();
        vbus
    }

    fn seen(&self) -> bool {
        self.session_seen || self.valid_seen
    }

    /// Whether VBUS is there now, by the sensors that count.
    fn sensed(&mut self) -> bool {
        let session = regs::read(OTGSC) & BSV != 0;
        let valid = regs::read(VBUS_DET_STAT) & VBUS_VALID != 0;
        self.session_seen |= session;
        self.valid_seen |= valid;
        self.wrong || !self.seen() || session || valid
    }

    /// The new state when it changed: back at once, gone after
    /// [`VBUS_DEBOUNCE`].
    fn update(&mut self) -> Option<bool> {
        if self.sensed() {
            self.absent_since = None;
            if self.present {
                return None;
            }
            self.present = true;
            return Some(true);
        }
        let since = *self.absent_since.get_or_insert_with(Instant::now);
        if !self.present || since.elapsed() < VBUS_DEBOUNCE {
            return None;
        }
        self.present = false;
        Some(false)
    }

    /// The computer sent a SETUP packet, so VBUS is there. True if the
    /// sensors said otherwise: from now on they don't count.
    fn proven(&mut self) -> bool {
        self.absent_since = None;
        if self.present {
            return false;
        }
        self.wrong = true;
        self.present = true;
        true
    }
}

/// The USB device: one vendor interface with a bulk OUT and a bulk IN
/// endpoint, see `prime_protocol`.
pub struct Usb {
    queue: Queue,
    /// The chip ID, sent as the serial number.
    serial: u64,
    control: Control,
    /// The computer chose configuration 1, and there was no bus reset since.
    configured: bool,
    /// The bulk packet size at the current speed: 512 or 64 bytes.
    packet: usize,
    /// A dTD for the next command is with the controller.
    command_primed: bool,
    /// Why the transfer that waits, or the next one, fails: the bulk
    /// transfers were cancelled.
    lost: Option<LinkError>,
    vbus: Vbus,
    /// When the pull-up went on.
    attached: Instant,
    /// Bus resets since then.
    resets: u32,
    /// The screen says that the computer does not reset the bus.
    hinted: bool,
}

impl Usb {
    /// Takes the controller over from the boot ROM: detaches (the computer
    /// sees the recovery-mode device go), sets the PHY and controller up
    /// again and attaches as `prime_protocol::VID`:`PID`, with `serial` (the
    /// chip ID) as the serial number. Returns once attached; enumeration
    /// happens while [`Link::receive`] and [`Link::send`] wait.
    pub async fn take_over(serial: u64) -> Result<Usb, UsbError> {
        if TAKEN.load(Ordering::Relaxed) {
            return Err(failed("taken over twice"));
        }
        TAKEN.store(true, Ordering::Relaxed);

        show(
            Row::Usb,
            format_args!("USB: stopping the boot ROM's device"),
        );
        let detached = bringup::detach();
        // This one may fail with the PHY as the ROM left it; the one after
        // the PHY's reset must not.
        let _ = bringup::reset_controller();

        show(Row::Usb, format_args!("USB: clocks and PHY"));
        bringup::clocks().map_err(failed)?;
        bringup::analog();
        bringup::reset_phy().map_err(failed)?;
        bringup::power_phy();
        Timer::after(PHY_SETTLE).await;
        bringup::usbnc();

        show(Row::Usb, format_args!("USB: starting the controller"));
        if !bringup::reset_controller() {
            return Err(failed("controller reset does not end"));
        }
        bringup::device_mode().map_err(failed)?;
        let queue = Queue::take();
        bringup::start(queue.list_address()).map_err(failed)?;

        show(Row::Usb, format_args!("USB: detached, attaching soon"));
        Timer::at(detached + DETACHED).await;
        let vbus = Vbus::new();
        bringup::attach();
        if vbus.seen() {
            show(
                Row::Usb,
                format_args!("USB: attached, waiting for the computer"),
            );
        } else {
            show(Row::Usb, format_args!("USB: attached, but no VBUS seen"));
        }
        Ok(Usb {
            queue,
            serial,
            control: Control::Idle,
            configured: false,
            packet: usize::from(HIGH_SPEED_PACKET),
            command_primed: false,
            lost: None,
            vbus,
            attached: Instant::now(),
            resets: 0,
            hinted: false,
        })
    }

    /// Detaches and stops the controller, before a restart.
    pub async fn shut_down(self) {
        show(Row::Usb, format_args!("USB: stopping"));
        if bringup::stop() {
            show(Row::Usb, format_args!("USB: stopped"));
        } else {
            show(Row::Usb, format_args!("USB: stopped, after a timeout"));
        }
    }

    /// Handles whatever the controller reports. Called from every wait.
    fn poll(&mut self) {
        let status = regs::read(USBSTS) & POLLED;
        if status != 0 {
            regs::write(USBSTS, status);
        }
        if status & URI != 0 {
            self.bus_reset();
        }
        if status & PCI != 0 {
            self.port_enabled();
        }
        // The bus is idle before the first reset too: that is no suspend.
        if status & SLI != 0 && self.resets > 0 {
            show(Row::Usb, format_args!("USB: suspended"));
        }
        self.check_vbus();
        self.control_progress();
        if setup_pending() {
            self.setup();
        }
        self.hint();
    }

    /// The computer reset the bus: back to address 0, not configured. As
    /// Linux and the reference manual do it: SETUPs and completions
    /// acknowledged, primes in flight ended, every endpoint flushed.
    fn bus_reset(&mut self) {
        regs::write(DEVICEADDR, 0);
        regs::write(ENDPTSETUPSTAT, regs::read(ENDPTSETUPSTAT));
        regs::write(ENDPTCOMPLETE, regs::read(ENDPTCOMPLETE));
        let idle = wait_until(PRIME_IDLE_LIMIT, || regs::read(ENDPTPRIME) == 0);
        let flushed = queue::flush(ALL_ENDPOINTS);
        if !(idle && flushed) {
            show(
                Row::Error,
                format_args!("USB: endpoints still busy after a bus reset"),
            );
        }
        regs::write(ENDPTCTRL1, BULK);
        self.configured = false;
        self.control = Control::Idle;
        self.command_primed = false;
        self.lost = Some(LinkError::Reset);
        self.resets = self.resets.saturating_add(1);
        show(Row::Usb, format_args!("USB: bus reset {}", self.resets));
    }

    /// The port is enabled: after a bus reset, when the speed is known, or
    /// after a resume.
    fn port_enabled(&self) {
        let speed = speed_name();
        if self.configured {
            show(Row::Usb, format_args!("USB: configured, {speed}"));
        } else {
            show(
                Row::Usb,
                format_args!("USB: bus reset {}, {speed}", self.resets),
            );
        }
    }

    fn check_vbus(&mut self) {
        match self.vbus.update() {
            Some(false) => {
                // Still configured: if VBUS only dipped, the transfers go
                // on; a new cable brings a bus reset.
                self.abort(LinkError::Disconnected);
                self.end_control();
                show(Row::Usb, format_args!("USB: no VBUS, cable pulled?"));
            }
            Some(true) => show(Row::Usb, format_args!("USB: VBUS is back")),
            None => {}
        }
    }

    /// Moves the control transfer on to its next stage when the controller
    /// finished one.
    fn control_progress(&mut self) {
        let done = match self.control {
            Control::Idle => return,
            Control::DataIn(tds) => self.queue.control_in_done(tds),
            Control::StatusOut => self.queue.control_out_done(),
            Control::StatusIn(_) => self.queue.control_in_done(1),
        };
        match (self.control, done) {
            (_, None) => {}
            (_, Some(Err(token))) => {
                show(
                    Row::Error,
                    format_args!("USB: control transfer failed, dTD token {token:08X}"),
                );
                self.end_control();
            }
            (Control::DataIn(_), Some(Ok(()))) => self.status_out(),
            (Control::StatusIn(Some(address)), Some(Ok(()))) => {
                self.control = Control::Idle;
                show(
                    Row::Usb,
                    format_args!("USB: address {address}, {}", speed_name()),
                );
            }
            (_, Some(Ok(()))) => self.control = Control::Idle,
        }
    }

    /// Cancels the control transfer.
    fn end_control(&mut self) {
        if !queue::flush(EP0_OUT | EP0_IN) {
            show(Row::Error, format_args!("USB: endpoint 0 does not stop"));
        }
        self.control = Control::Idle;
    }

    /// The computer took the reply; it answers with a zero-length packet.
    fn status_out(&mut self) {
        self.control = Control::Idle;
        // A new SETUP replaces this transfer; it comes next.
        if setup_pending() {
            return;
        }
        let primed = self.queue.prime_status_out();
        self.control = Control::StatusOut;
        if !primed {
            show(
                Row::Error,
                format_args!("USB: endpoint 0 OUT does not start"),
            );
        }
    }

    /// A SETUP packet came: answers it.
    fn setup(&mut self) {
        let Some(bytes) = self.read_setup() else {
            show(Row::Error, format_args!("USB: SETUP packets keep coming"));
            return;
        };
        if self.vbus.proven() {
            show(
                Row::Error,
                format_args!("USB: the VBUS sensors are wrong, ignoring them"),
            );
        }
        // A SETUP ends the control transfer before it, finished or not.
        self.end_control();
        regs::write(ENDPTCOMPLETE, EP0_OUT | EP0_IN);
        regs::modify(ENDPTCTRL0, RXS | TXS, 0);
        let setup = Setup::parse(bytes);
        let answer = self.answer(&setup);
        // An even newer SETUP: that one counts, in the next poll.
        if setup_pending() {
            return;
        }
        match answer {
            Answer::Data(length) if setup.length > 0 => {
                self.data_in(length, usize::from(setup.length))
            }
            Answer::Data(_) | Answer::Status => self.status_in(None),
            Answer::Address(address) => self.status_in(Some(address)),
            Answer::Stall => {
                // Both directions, as Linux does; the next SETUP clears it.
                regs::modify(ENDPTCTRL0, 0, RXS | TXS);
                let Setup {
                    request_type,
                    request,
                    value,
                    index,
                    length,
                } = setup;
                show(
                    Row::Usb,
                    format_args!(
                        "USB: refused {request_type:02x} {request:02x} {value:04x} \
                         {index:04x} {length:04x}"
                    ),
                );
            }
        }
    }

    /// The SETUP packet in endpoint 0's queue head, copied while the setup
    /// tripwire says that no newer one overwrote it meanwhile (the reference
    /// manual's way, and Linux's). `None` if they keep coming.
    fn read_setup(&self) -> Option<[u8; 8]> {
        // First, as Linux does: endpoint 0 can't be primed while it is set.
        regs::write(ENDPTSETUPSTAT, EP0_OUT);
        let mut bytes = None;
        for _ in 0..SETUP_TRIES {
            regs::modify(USBCMD, 0, SUTW);
            regs::dsb();
            let copy = self.queue.setup_bytes();
            regs::dsb();
            if regs::read(USBCMD) & SUTW != 0 {
                bytes = Some(copy);
                break;
            }
        }
        regs::modify(USBCMD, SUTW, 0);
        bytes
    }

    /// What USB chapter 9 and the protocol want for `setup`. Does what the
    /// request asks for, apart from the transfer's data and status stages.
    fn answer(&mut self, setup: &Setup) -> Answer {
        match requests::decode(setup) {
            Request::GetDescriptor { kind, index } => {
                let mut bytes = [0; CONTROL_BYTES];
                let high_speed = high_speed();
                match requests::descriptor(kind, index, high_speed, self.serial, &mut bytes) {
                    Some(length) => self.reply(&bytes[..length]),
                    None => Answer::Stall,
                }
            }
            Request::SetAddress(address) => {
                // With USBADRA the controller takes the address only after
                // the status stage, as USB wants.
                regs::write(DEVICEADDR, u32::from(address) << USBADR_SHIFT | USBADRA);
                Answer::Address(address)
            }
            Request::GetConfiguration => self.reply(&[u8::from(self.configured)]),
            Request::SetConfiguration(0) => {
                self.deconfigure();
                Answer::Status
            }
            Request::SetConfiguration(1) => {
                self.configure();
                Answer::Status
            }
            // Bus powered, no remote wakeup.
            Request::GetDeviceStatus => self.reply(&[0, 0]),
            Request::GetInterfaceStatus if self.configured => self.reply(&[0, 0]),
            Request::GetEndpointStatus(endpoint) => match self.halted(endpoint) {
                Some(halted) => self.reply(&[u8::from(halted), 0]),
                None => Answer::Stall,
            },
            Request::Halt { endpoint, halt } => {
                if self.halt(endpoint, halt) {
                    Answer::Status
                } else {
                    Answer::Stall
                }
            }
            Request::GetInterface if self.configured => self.reply(&[0]),
            Request::SetInterface(0) if self.configured => {
                // Like a new configuration: the data toggles start over.
                self.abort(LinkError::Reset);
                endpoint_control(RXS | TXS, RXR | TXR);
                Answer::Status
            }
            Request::Reset => {
                self.reset_session();
                Answer::Status
            }
            _ => Answer::Stall,
        }
    }

    fn reply(&self, bytes: &[u8]) -> Answer {
        self.queue.write_control(bytes);
        Answer::Data(bytes.len().min(CONTROL_BYTES))
    }

    /// Sends the reply in the control buffer, `length` bytes, to a request
    /// that asked for at most `asked`.
    fn data_in(&mut self, length: usize, asked: usize) {
        let length = length.min(asked);
        // A reply shorter than asked for ends with a short packet, which is
        // a zero-length one if the reply fills its last packet.
        let zlp = length > 0 && length < asked && length.is_multiple_of(CONTROL_PACKET);
        let (tds, primed) = self.queue.prime_control_in(length, zlp);
        self.control = Control::DataIn(tds);
        if !primed {
            show(
                Row::Error,
                format_args!("USB: endpoint 0 IN does not start"),
            );
        }
    }

    /// The status stage of a request without data: a zero-length packet.
    fn status_in(&mut self, address: Option<u8>) {
        let (_, primed) = self.queue.prime_control_in(0, false);
        self.control = Control::StatusIn(address);
        if !primed {
            show(
                Row::Error,
                format_args!("USB: endpoint 0 IN does not start"),
            );
        }
    }

    /// SET_CONFIGURATION(1): the bulk endpoints start from scratch, with the
    /// packet size of the current speed and the data toggles at DATA0.
    fn configure(&mut self) {
        self.abort(LinkError::Reset);
        let packet = if high_speed() {
            HIGH_SPEED_PACKET
        } else {
            FULL_SPEED_PACKET
        };
        self.packet = usize::from(packet);
        self.queue.open_bulk(self.packet);
        regs::dsb();
        regs::write(ENDPTCTRL1, RXE | RXR | TXE | TXR | BULK);
        self.configured = true;
        show(Row::Usb, format_args!("USB: configured, {}", speed_name()));
    }

    /// SET_CONFIGURATION(0): back to the address state, bulk endpoints off.
    fn deconfigure(&mut self) {
        self.abort(LinkError::Reset);
        regs::write(ENDPTCTRL1, BULK);
        self.configured = false;
        show(Row::Usb, format_args!("USB: not configured"));
    }

    /// GET_STATUS of an endpoint: whether it is halted. `None` for one that
    /// does not exist (now).
    fn halted(&self, endpoint: u8) -> Option<bool> {
        let control = regs::read(ENDPTCTRL1);
        match endpoint {
            0x00 | 0x80 => Some(false),
            EP_OUT if self.configured => Some(control & RXS != 0),
            EP_IN if self.configured => Some(control & TXS != 0),
            _ => None,
        }
    }

    /// SET_FEATURE (`halt`) or CLEAR_FEATURE of ENDPOINT_HALT. Clearing
    /// resets the data toggle too, halted or not: the computer uses it to
    /// get back in step, and drops what it had queued, so the transfers
    /// here are cancelled. False for an endpoint that does not exist (now).
    fn halt(&mut self, endpoint: u8, halt: bool) -> bool {
        let (stall, toggle) = match endpoint {
            0x00 | 0x80 => return !halt,
            EP_OUT if self.configured => (RXS, RXR),
            EP_IN if self.configured => (TXS, TXR),
            _ => return false,
        };
        self.abort(LinkError::Reset);
        if halt {
            endpoint_control(0, stall);
        } else {
            endpoint_control(stall, toggle);
        }
        true
    }

    /// The vendor request REQUEST_RESET: whatever went on over the bulk
    /// endpoints is over, and the next command is welcome. The data toggles
    /// stay: the computer keeps its own.
    fn reset_session(&mut self) {
        self.abort(LinkError::Reset);
        if self.configured && self.vbus.present {
            self.prime_command();
            let speed = speed_name();
            show(
                Row::Usb,
                format_args!("USB: configured, {speed}; session reset"),
            );
        } else {
            show(Row::Usb, format_args!("USB: session reset, not configured"));
        }
    }

    /// Cancels the bulk transfers: the Link call that waits for one, or the
    /// next call, fails with `error`.
    fn abort(&mut self, error: LinkError) {
        self.cancel_bulk();
        self.lost = Some(error);
    }

    fn cancel_bulk(&mut self) {
        if !queue::flush(EP1_OUT | EP1_IN) {
            show(Row::Error, format_args!("USB: bulk endpoints do not stop"));
        }
        regs::write(ENDPTCOMPLETE, EP1_OUT | EP1_IN);
        self.command_primed = false;
    }

    /// Cancels what is primed on the bulk OUT endpoint.
    fn cancel_out(&mut self) {
        if !queue::flush(EP1_OUT) {
            show(
                Row::Error,
                format_args!("USB: bulk OUT endpoint does not stop"),
            );
        }
        regs::write(ENDPTCOMPLETE, EP1_OUT);
        self.command_primed = false;
    }

    fn prime_command(&mut self) {
        regs::write(ENDPTCOMPLETE, EP1_OUT);
        if !self.queue.prime_command(self.packet) {
            show(
                Row::Error,
                format_args!("USB: bulk OUT endpoint does not start"),
            );
        }
        self.command_primed = true;
    }

    /// How many bytes came in the next packet on the bulk OUT endpoint (a
    /// command, or a part of a longer transfer), or `None` while none came.
    /// Primes the endpoint for it first.
    fn command(&mut self) -> Option<Result<usize, LinkError>> {
        if !self.configured || !self.vbus.present {
            return None;
        }
        if !self.command_primed {
            self.prime_command();
            return None;
        }
        let done = self.queue.command_done(self.packet)?;
        self.command_primed = false;
        regs::write(ENDPTCOMPLETE, EP1_OUT);
        match done {
            Ok(length) => Some(Ok(length)),
            Err(token) => {
                show(
                    Row::Error,
                    format_args!("USB: receiving failed, dTD token {token:08X}"),
                );
                self.cancel_bulk();
                Some(Err(LinkError::Failed))
            }
        }
    }

    /// Whether a bulk IN transfer can start now.
    fn ready(&mut self) -> Result<(), LinkError> {
        if let Some(error) = self.lost.take() {
            return Err(error);
        }
        if !self.vbus.present {
            return Err(LinkError::Disconnected);
        }
        if !self.configured {
            return Err(LinkError::Reset);
        }
        Ok(())
    }

    /// When the computer does not even reset the bus, the screen says so,
    /// once, with what the port sees.
    fn hint(&mut self) {
        if self.hinted || self.resets > 0 || self.attached.elapsed() < NO_HOST {
            return;
        }
        self.hinted = true;
        let (port, otg) = (regs::read(PORTSC1), regs::read(OTGSC));
        show(
            Row::Error,
            format_args!("USB: no bus reset from the computer\nPORTSC1 {port:08X} OTGSC {otg:08X}"),
        );
    }
}

impl Link for Usb {
    /// One transfer, cut to `buf.len()`. After a whole packet the transfer
    /// may go on: the packets after it are taken too, until it ends (see
    /// [`TRANSFER_GAP`]), so that its rest can't pass for the next command.
    /// A [`Wait::Short`] ends after [`COMPUTER_WAIT`], whatever came until
    /// then; the endpoint stays primed for the next command.
    async fn receive(&mut self, buf: &mut [u8], wait: Wait) -> Result<usize, LinkError> {
        let started = Instant::now();
        let mut kept = 0;
        // When the last packet came, if it was a whole one.
        let mut going_on: Option<Instant> = None;
        loop {
            self.poll();
            if let Some(error) = self.lost.take() {
                return Err(error);
            }
            match self.command() {
                Some(Err(error)) => return Err(error),
                Some(Ok(length)) => {
                    kept += self.queue.read_command(&mut buf[kept..], length);
                    // A short packet ends the transfer.
                    if length < self.packet {
                        return Ok(kept);
                    }
                    going_on = Some(Instant::now());
                }
                // It ended on a whole packet, without a zero-length one.
                None if going_on.is_some_and(|last| last.elapsed() >= TRANSFER_GAP) => {
                    return Ok(kept);
                }
                None => {}
            }
            if over(wait, started) {
                show(
                    Row::Error,
                    format_args!(
                        "USB: no command from the computer for {} s",
                        COMPUTER_WAIT.as_secs()
                    ),
                );
                return Err(LinkError::Failed);
            }
            yield_now().await;
        }
    }

    /// One block of a write, by DMA straight into `buf`, which has to be in
    /// `.dma` (`PLAN.md` rule 8). The endpoint is primed for it only now,
    /// with dTDs for exactly `buf.len()` bytes, and is idle again on return.
    /// A transfer that a short packet ends early returns its length; the
    /// dTDs after it are cancelled, so that they don't take the next one.
    /// Waits at most [`COMPUTER_WAIT`]. Its own failures are
    /// [`LinkError::Failed`], with the details on the screen.
    async fn receive_block(&mut self, buf: &mut [u8]) -> Result<usize, LinkError> {
        if !queue::in_dma(buf) {
            show(Row::Error, format_args!("USB: block buffer is not in .dma"));
            return Err(LinkError::Failed);
        }
        self.poll();
        self.ready()?;
        if self.command_primed {
            // Not expected: the command endpoint is primed only while a
            // command is awaited. What came there already is not taken for
            // a part of the block.
            let came = self.queue.command_done(self.packet).is_some();
            self.cancel_out();
            if came {
                return Ok(0);
            }
        }
        regs::write(ENDPTCOMPLETE, EP1_OUT);
        let Some((mut batch, primed)) = self.queue.prime_bulk_out(buf) else {
            show(Row::Error, format_args!("USB: block too long for its dTDs"));
            return Err(LinkError::Failed);
        };
        if !primed {
            show(
                Row::Error,
                format_args!("USB: bulk OUT endpoint does not start"),
            );
        }
        let started = Instant::now();
        loop {
            self.poll();
            // `abort` has cancelled the dTDs already.
            if let Some(error) = self.lost.take() {
                return Err(error);
            }
            match self.queue.bulk_out_done(&mut batch) {
                None if over(Wait::Short, started) => {
                    show(
                        Row::Error,
                        format_args!(
                            "USB: no block from the computer for {} s",
                            COMPUTER_WAIT.as_secs()
                        ),
                    );
                    self.cancel_out();
                    return Err(LinkError::Failed);
                }
                None => yield_now().await,
                Some(Ok(received)) => {
                    if received.early {
                        self.cancel_out();
                    }
                    regs::write(ENDPTCOMPLETE, EP1_OUT);
                    return Ok(received.length);
                }
                Some(Err(token)) => {
                    show(
                        Row::Error,
                        format_args!("USB: receiving a block failed, dTD token {token:08X}"),
                    );
                    self.cancel_bulk();
                    return Err(LinkError::Failed);
                }
            }
        }
    }

    /// A [`Wait::Short`] ends after [`COMPUTER_WAIT`]: what the computer did
    /// not take by then is cancelled.
    async fn send(&mut self, data: &[u8], wait: Wait) -> Result<(), LinkError> {
        // The controller reads `data` by DMA, as it is; that needs memory
        // without a cache in between, like serve's buffer in `.dma`. (A
        // zero-length packet reads nothing.)
        if !data.is_empty() && !queue::in_dma(data) {
            show(Row::Error, format_args!("USB: data to send is not in .dma"));
            return Err(LinkError::Failed);
        }
        self.poll();
        self.ready()?;
        let zlp = data.len().is_multiple_of(self.packet);
        let started = Instant::now();
        let mut from = 0;
        loop {
            regs::write(ENDPTCOMPLETE, EP1_IN);
            let (mut batch, primed) = self.queue.prime_bulk_in(data, from, zlp);
            if !primed {
                show(
                    Row::Error,
                    format_args!("USB: bulk IN endpoint does not start"),
                );
            }
            loop {
                self.poll();
                if let Some(error) = self.lost.take() {
                    return Err(error);
                }
                match self.queue.bulk_in_done(&mut batch) {
                    None if over(wait, started) => {
                        show(
                            Row::Error,
                            format_args!(
                                "USB: the computer took no answer for {} s",
                                COMPUTER_WAIT.as_secs()
                            ),
                        );
                        self.cancel_bulk();
                        return Err(LinkError::Failed);
                    }
                    None => yield_now().await,
                    Some(Ok(())) => break,
                    Some(Err(token)) => {
                        show(
                            Row::Error,
                            format_args!("USB: sending failed, dTD token {token:08X}"),
                        );
                        self.cancel_bulk();
                        return Err(LinkError::Failed);
                    }
                }
            }
            if batch.end >= data.len() {
                return Ok(());
            }
            from = batch.end;
        }
    }
}

/// Whether a wait for the computer since `started` has to end.
fn over(wait: Wait, started: Instant) -> bool {
    wait == Wait::Short && started.elapsed() >= COMPUTER_WAIT
}

fn failed(reason: &'static str) -> UsbError {
    show(Row::Usb, format_args!("USB: failed: {reason}"));
    UsbError(reason)
}

/// Whether the port runs at high speed (decided in the bus reset).
fn high_speed() -> bool {
    regs::read(PORTSC1) & PSPD == PSPD_HIGH
}

fn speed_name() -> &'static str {
    if high_speed() {
        "high speed"
    } else {
        "full speed"
    }
}

fn setup_pending() -> bool {
    regs::read(ENDPTSETUPSTAT) & EP0_OUT != 0
}

/// Endpoint 1's stall bits in `clear` off, then the bits in `set` on (stall
/// or data toggle reset). The toggle reset bits read back are not written
/// again, so that no toggle is reset by accident.
fn endpoint_control(clear: u32, set: u32) {
    let value = regs::read(ENDPTCTRL1) & !(RXR | TXR) & !clear | set;
    regs::write(ENDPTCTRL1, value);
}
