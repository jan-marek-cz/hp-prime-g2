//! The USB connection to the Rust helper, with nusb: plain blocking calls, no
//! libusb, no async runtime.
//!
//! The helper is a vendor device ([`VID`]:[`PID`], named [`PRODUCT`]) with one
//! interface: bulk OUT for commands, bulk IN for replies. No driver of the
//! system wants such an interface, so on macOS a normal user may open it:
//! unlike uuu, this needs no sudo. Linux needs a udev rule for it (README.md,
//! "Backup with the Rust helper").
//!
//! Every wait here has a timeout: a calculator that was reset or unplugged
//! must not make `prime` hang.
//!
//! [`UsbLink`] reaches the device through two small traits, [`Port`] and
//! [`Pipe`], which nusb's interface and endpoints implement. The tests put a
//! stand-in behind them, to check the queueing and the error handling without
//! a calculator.

use std::thread;
use std::time::{Duration, Instant};

use nusb::transfer::{
    Buffer, Bulk, Completion, ControlOut, ControlType, EndpointDirection, In, Out, Recipient,
    TransferError,
};
use nusb::{DeviceInfo, Endpoint, ErrorKind, Interface, MaybeFuture, Speed};
use prime_protocol::{EP_IN, EP_OUT, INTERFACE, PID, REQUEST_RESET, VID};

use crate::Result;
use crate::rust_helper::Transport;

pub use prime_protocol::PRODUCT;

/// IN transfers kept queued during a read: while `prime` handles one block,
/// the computer's USB controller already asks the helper for the next ones.
const IN_FLIGHT: usize = 4;
const SEND_TIMEOUT: Duration = Duration::from_secs(2);
const CONTROL_TIMEOUT: Duration = Duration::from_secs(2);
/// How long cancelled transfers may take to come back.
const DRAIN_TIMEOUT: Duration = Duration::from_secs(3);
/// Just after the device shows up, opening it may fail for a moment.
const OPEN_TIMEOUT: Duration = Duration::from_secs(3);
const POLL: Duration = Duration::from_millis(200);
/// After the reset request: time for the helper to drop what it had queued
/// before the next command comes.
const AFTER_RESET: Duration = Duration::from_millis(100);

/// What macOS says about a transfer when the cable was pulled during it
/// (`kIOReturnNotResponding`, seen on the G2 in a read and in a write). nusb
/// has no name for it. Linux and Windows have no error with this number.
const NOT_RESPONDING: u32 = 0xe000_02ed;

const OUT_OF_STEP: &str =
    "the USB connection to the helper is out of step: press RESET on the calculator's back";

/// The devices with the helper's USB ID, the helper or not. Listing needs no
/// permission. The system reads the names when a device plugs in.
fn with_our_id() -> Result<Vec<DeviceInfo>> {
    Ok(nusb::list_devices()
        .wait()
        .map_err(|e| format!("could not list the USB devices: {e}"))?
        .filter(|d| d.vendor_id() == VID && d.product_id() == PID)
        .collect())
}

fn is_helper(device: &DeviceInfo) -> bool {
    device.product_string() == Some(PRODUCT)
}

/// The helper's device, if it is on USB.
pub fn find() -> Result<Option<DeviceInfo>> {
    Ok(with_our_id()?.into_iter().find(is_helper))
}

/// Whether the helper's device is on USB now.
pub fn present() -> bool {
    find().is_ok_and(|device| device.is_some())
}

/// A note about devices that have the helper's USB ID but not its name, if
/// there are any: `prime` leaves them alone. A helper whose name the system
/// could not read would be one of them.
pub fn strangers_note() -> Option<String> {
    let names: Vec<String> = with_our_id()
        .unwrap_or_default()
        .iter()
        .filter(|d| !is_helper(d))
        .map(|d| match d.product_string() {
            Some(name) => format!("the device \"{name}\""),
            None => "a device without a name".to_owned(),
        })
        .collect();
    let (has, it) = if names.len() == 1 {
        ("has", "it")
    } else {
        ("have", "them")
    };
    (!names.is_empty()).then(|| {
        format!(
            "Note: on USB, {} {has} the helper's ID {VID:04x}:{PID:04x} (pid.codes'\n\
             shared test ID) but not its name \"{PRODUCT}\". prime leaves {it} alone.",
            names.join(", ")
        )
    })
}

/// Wait up to `timeout` for the helper's device. `hint` is printed once if
/// that takes more than a few seconds (nothing if it is empty).
pub fn wait_for(timeout: Duration, hint: &str) -> Result<Option<DeviceInfo>> {
    let start = Instant::now();
    let mut hinted = hint.is_empty();
    loop {
        if let Some(device) = find()? {
            return Ok(Some(device));
        }
        if start.elapsed() >= timeout {
            return Ok(None);
        }
        if !hinted && start.elapsed() >= Duration::from_secs(3) {
            println!("{hint}");
            hinted = true;
        }
        thread::sleep(POLL);
    }
}

/// Open the helper's device and claim its interface.
pub fn open(device: &DeviceInfo) -> Result<UsbLink> {
    if let Some(speed) = device.speed()
        && speed != Speed::High
    {
        println!(
            "Note: the calculator is connected at {} speed, not high speed, so the\n\
             copy is slow. Another USB port or cable may help.",
            format!("{speed:?}").to_lowercase()
        );
    }
    // Right after the device shows up, macOS may not let us open it yet or
    // may not have published its interface, and on Linux udev may not have
    // set the permissions yet: try again for a moment.
    let deadline = Instant::now() + OPEN_TIMEOUT;
    let interface = loop {
        match try_open(device) {
            Ok(interface) => break interface,
            Err(e) if e.kind() != ErrorKind::Disconnected && Instant::now() < deadline => {
                thread::sleep(Duration::from_millis(100))
            }
            Err(e) => return Err(open_error(e).into()),
        }
    };
    if let Some(class) = interface.descriptor().map(|d| d.class())
        && class != 0xFF
    {
        return Err(format!(
            "the USB device {VID:04x}:{PID:04x} is not prime's helper (interface class \
             {class:#04x}). That ID is shared by test devices: unplug the others."
        )
        .into());
    }
    UsbLink::new(interface)
}

fn try_open(device: &DeviceInfo) -> std::result::Result<Interface, nusb::Error> {
    let device = device.open().wait()?;
    // A device is configured by the system only if a driver wants it, or if
    // its class is 0. If the helper's isn't, its interface does not exist
    // until a configuration is chosen.
    if device.active_configuration().is_err() {
        device.set_configuration(1).wait()?;
    }
    device.claim_interface(INTERFACE).wait()
}

fn open_error(e: nusb::Error) -> String {
    match e.kind() {
        ErrorKind::PermissionDenied => format!(
            "no permission to open the helper's USB device {VID:04x}:{PID:04x} ({e}).\n\
             On Linux, add the udev rule from README.md, \"Backup with the Rust helper\"."
        ),
        ErrorKind::Busy => format!(
            "another program uses the helper's USB device ({e}): is another `prime` running?"
        ),
        ErrorKind::Disconnected => {
            "the helper's USB device went away while it was being opened".to_owned()
        }
        _ => format!("could not open the helper's USB device: {e}"),
    }
}

/// One bulk endpoint, as [`UsbLink`] uses it: nusb's, or a stand-in in the
/// tests. The methods are nusb's.
pub trait Pipe {
    /// Queue a transfer: for OUT the bytes to send, for IN a buffer of the
    /// length to ask for. It comes back from `wait_next_complete`.
    fn submit(&mut self, buffer: Buffer);

    /// Transfers queued that have not come back.
    fn pending(&self) -> usize;

    /// The next transfer that came back, in the order they were queued, or
    /// `None` after `timeout`; then it stays queued. Only while one is
    /// queued: nusb panics otherwise.
    fn wait_next_complete(&mut self, timeout: Duration) -> Option<Completion>;

    /// Cancel what is queued. The transfers still come back, cancelled.
    fn cancel_all(&mut self);

    /// CLEAR_FEATURE(ENDPOINT_HALT): the endpoint is no longer halted, and
    /// its data toggle starts over, on both ends (but see `UsbLink::resync`).
    /// Only with nothing queued. Errors are ignored: the next transfer shows
    /// whether it worked.
    fn clear_halt(&mut self);

    fn max_packet_size(&self) -> usize;
}

impl<Dir: EndpointDirection> Pipe for Endpoint<Bulk, Dir> {
    fn submit(&mut self, buffer: Buffer) {
        Endpoint::submit(self, buffer)
    }

    fn pending(&self) -> usize {
        Endpoint::pending(self)
    }

    fn wait_next_complete(&mut self, timeout: Duration) -> Option<Completion> {
        Endpoint::wait_next_complete(self, timeout)
    }

    fn cancel_all(&mut self) {
        Endpoint::cancel_all(self)
    }

    fn clear_halt(&mut self) {
        let _ = Endpoint::clear_halt(self).wait();
    }

    fn max_packet_size(&self) -> usize {
        Endpoint::max_packet_size(self)
    }
}

/// The helper's interface, as [`UsbLink`] uses it: nusb's, or a stand-in in
/// the tests.
pub trait Port {
    type OutPipe: Pipe;
    type InPipe: Pipe;

    /// Open the two bulk endpoints, [`EP_OUT`] and [`EP_IN`].
    fn endpoints(&self) -> std::result::Result<(Self::OutPipe, Self::InPipe), String>;

    /// SET_INTERFACE with alternate setting 0, the only one. Both ends start
    /// the interface's bulk endpoints over, with their data toggles at DATA0
    /// (USB 2.0, 9.1.1.5). Only while no endpoint is open, as nusb wants.
    fn select_interface(&self) -> std::result::Result<(), String>;

    /// The vendor request [`REQUEST_RESET`] on the control endpoint.
    fn request_reset(&self) -> std::result::Result<(), TransferError>;
}

impl Port for Interface {
    type OutPipe = Endpoint<Bulk, Out>;
    type InPipe = Endpoint<Bulk, In>;

    fn endpoints(&self) -> std::result::Result<(Self::OutPipe, Self::InPipe), String> {
        let unexpected =
            |e: nusb::Error| format!("the helper's USB interface is not as expected: {e}");
        Ok((
            self.endpoint::<Bulk, Out>(EP_OUT).map_err(unexpected)?,
            self.endpoint::<Bulk, In>(EP_IN).map_err(unexpected)?,
        ))
    }

    fn select_interface(&self) -> std::result::Result<(), String> {
        self.set_alt_setting(0).wait().map_err(|e| e.to_string())
    }

    fn request_reset(&self) -> std::result::Result<(), TransferError> {
        let request = ControlOut {
            control_type: ControlType::Vendor,
            recipient: Recipient::Interface,
            request: REQUEST_RESET,
            value: 0,
            index: INTERFACE.into(),
            data: &[],
        };
        self.control_out(request, CONTROL_TIMEOUT).wait()
    }
}

/// The helper's two bulk endpoints, and the control endpoint through its
/// interface.
pub struct UsbLink<P: Port = Interface> {
    port: P,
    /// `None` once a transfer that was cancelled did not come back: then the
    /// endpoints can't be used any more.
    pipes: Option<Pipes<P>>,
    /// How long cancelled transfers may take to come back (shorter in the
    /// tests).
    drain_timeout: Duration,
}

struct Pipes<P: Port> {
    out: P::OutPipe,
    inp: P::InPipe,
    /// Requested length of the IN transfers in the queue.
    queued: usize,
}

impl<P: Port> UsbLink<P> {
    pub fn new(port: P) -> Result<UsbLink<P>> {
        let (out, inp) = port.endpoints()?;
        Ok(UsbLink {
            port,
            pipes: Some(Pipes {
                out,
                inp,
                queued: 0,
            }),
            drain_timeout: DRAIN_TIMEOUT,
        })
    }

    fn pipes(&mut self) -> Result<&mut Pipes<P>> {
        self.pipes.as_mut().ok_or_else(|| OUT_OF_STEP.into())
    }

    /// Drop the IN transfers in the queue, after a timeout or an error. A
    /// stalled endpoint is cleared too, once nothing is queued.
    fn abort_in(&mut self, stalled: bool) {
        let timeout = self.drain_timeout;
        let Some(pipes) = &mut self.pipes else {
            return;
        };
        if !drain(&mut pipes.inp, timeout) {
            self.pipes = None;
        } else if stalled {
            pipes.inp.clear_halt();
        }
    }

    /// Start both bulk endpoints over, on both ends, with nothing queued.
    ///
    /// Every packet carries a data toggle bit, which both ends keep count
    /// of. When they disagree, the receiving end takes the next packet for a
    /// repeat of the last one and drops it without a word: a command, or a
    /// piece of a block, would be lost. They can come to disagree when the
    /// system starts its side over and the helper does not, for example when
    /// a new `prime` opens the interface after an earlier one stopped.
    ///
    /// SET_INTERFACE starts both sides over (USB 2.0, 9.1.1.5). Then both
    /// halts are cleared, which does the same in another way. Each covers
    /// for the other: Linux before 4.17 does not start its own side over when
    /// a halt that is not set is cleared, on the xHCI (USB 3) controllers of
    /// most computers, and whether macOS does so for a SET_INTERFACE that
    /// changes nothing is not known. The helper does both.
    ///
    /// Returns a note for the user if SET_INTERFACE did not work.
    fn resync(&mut self) -> std::result::Result<Option<String>, String> {
        // nusb changes the interface only while no endpoint is open.
        self.pipes = None;
        let note = self
            .port
            .select_interface()
            .err()
            .map(|e| format!("SET_INTERFACE did not work ({e}); clearing the halts only."));
        let (mut out, mut inp) = self.port.endpoints()?;
        out.clear_halt();
        inp.clear_halt();
        self.pipes = Some(Pipes {
            out,
            inp,
            queued: 0,
        });
        Ok(note)
    }

    /// What [`Transport::reset`] does. Returns notes for the user about what
    /// did not work but can be done without. When the helper does not answer
    /// at all, there is only the error: with the cable out, nothing works,
    /// and notes about the parts would hide that.
    fn start_over(&mut self) -> Result<Vec<String>> {
        // First drop what is queued here, so that nothing the helper sent
        // for the old command can end up in the answer to the next one.
        let timeout = self.drain_timeout;
        let drained = match &mut self.pipes {
            Some(pipes) => {
                let inp = drain(&mut pipes.inp, timeout);
                let out = drain(&mut pipes.out, timeout);
                inp && out
            }
            None => false,
        };
        let resynced = if drained {
            self.resync()
        } else {
            self.pipes = None;
            Err(OUT_OF_STEP.to_owned())
        };
        // Then the helper drops the command it was answering, and waits for
        // the next one; also when the endpoints here can't be used.
        let refused = match self.port.request_reset() {
            Ok(()) => {
                thread::sleep(AFTER_RESET);
                None
            }
            // A helper that refuses the request can still answer commands;
            // it only can't be stopped half way.
            Err(TransferError::Stall) => {
                Some("the helper refused the reset request; going on without.".to_owned())
            }
            Err(e) => return Err(transfer_error("resetting the helper's connection", e).into()),
        };
        Ok(resynced?.into_iter().chain(refused).collect())
    }
}

/// Cancel what is queued on a pipe and wait until it is back. Whether it all
/// came back within `timeout`.
fn drain(pipe: &mut impl Pipe, timeout: Duration) -> bool {
    if pipe.pending() == 0 {
        return true;
    }
    pipe.cancel_all();
    let deadline = Instant::now() + timeout;
    while pipe.pending() > 0 && Instant::now() < deadline {
        let _ = pipe.wait_next_complete(Duration::from_millis(200));
    }
    pipe.pending() == 0
}

fn transfer_error(what: &str, e: TransferError) -> String {
    match e {
        TransferError::Disconnected | TransferError::Unknown(NOT_RESPONDING) => {
            format!("{what}: the calculator no longer answers on USB (cable unplugged, or reset?)")
        }
        e => format!("{what}: {e}"),
    }
}

impl<P: Port> Transport for UsbLink<P> {
    fn send(&mut self, data: &[u8]) -> Result<()> {
        let timeout = self.drain_timeout;
        let pipes = self.pipes()?;
        if pipes.out.pending() > 0 {
            return Err("internal: an earlier command is still queued".into());
        }
        pipes.out.submit(Buffer::from(data.to_vec()));
        match pipes.out.wait_next_complete(SEND_TIMEOUT) {
            Some(Completion {
                status: Ok(()),
                actual_len,
                ..
            }) if actual_len == data.len() => Ok(()),
            Some(Completion {
                status: Ok(()),
                actual_len,
                ..
            }) => Err(format!("the helper took {actual_len} of {} bytes", data.len()).into()),
            Some(Completion { status: Err(e), .. }) => {
                if e == TransferError::Stall {
                    pipes.out.clear_halt();
                }
                Err(transfer_error("sending to the helper", e).into())
            }
            None => {
                if !drain(&mut pipes.out, timeout) {
                    self.pipes = None;
                }
                Err(format!(
                    "the helper did not take what prime sent within {} s (no answer on USB)",
                    SEND_TIMEOUT.as_secs()
                )
                .into())
            }
        }
    }

    fn receive(&mut self, max: usize, ahead: usize, timeout: Duration) -> Result<Vec<u8>> {
        let pipes = self.pipes()?;
        let packet = pipes.inp.max_packet_size().max(1);
        if max == 0 || !max.is_multiple_of(packet) {
            return Err(
                format!("internal: {max} bytes is not a whole number of USB packets").into(),
            );
        }
        if pipes.inp.pending() > 0 && pipes.queued != max {
            return Err("internal: transfers of another size are still queued".into());
        }
        // The transfers in the queue are the next ones the helper sends, in
        // order: this one and up to `ahead` more of the same size.
        let wanted = (1 + ahead).min(IN_FLIGHT);
        while pipes.inp.pending() < wanted {
            pipes.inp.submit(Buffer::new(max));
        }
        pipes.queued = max;
        match pipes.inp.wait_next_complete(timeout) {
            // What came: at most `max` bytes, ended by a short packet.
            Some(Completion {
                status: Ok(()),
                buffer,
                ..
            }) => Ok(buffer.into_vec()),
            Some(Completion { status: Err(e), .. }) => {
                self.abort_in(e == TransferError::Stall);
                Err(transfer_error("reading from the helper", e).into())
            }
            None => {
                self.abort_in(false);
                Err(format!("no answer from the helper within {} s", timeout.as_secs()).into())
            }
        }
    }

    fn reset(&mut self) -> Result<()> {
        for note in self.start_over()? {
            println!("Note: {note}");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::VecDeque;
    use std::rc::Rc;

    use super::*;

    /// How the next transfer on an endpoint comes back.
    #[derive(Clone, Debug)]
    enum Then {
        /// IN: with these bytes.
        Done(Vec<u8>),
        /// OUT: having sent all its bytes.
        Sent,
        /// OUT: having sent this many bytes.
        Took(usize),
        Fails(TransferError),
        /// Not by itself: only when it is cancelled.
        Late,
    }

    const NAMES: [&str; 2] = ["OUT", "IN"];

    /// The stand-in device: what it will do, and what was done to it.
    #[derive(Default)]
    struct Device {
        /// How the next transfers on OUT and IN come back, in order.
        script: [VecDeque<Then>; 2],
        /// The transfers queued on OUT and IN: the length asked for, and
        /// whether they were cancelled.
        queue: [VecDeque<(usize, bool)>; 2],
        /// Cancelled transfers never come back.
        stuck: bool,
        refuses_set_interface: bool,
        reset_error: Option<TransferError>,
        open: u32,
        log: Vec<String>,
    }

    struct FakePort(Rc<RefCell<Device>>);

    struct FakePipe {
        device: Rc<RefCell<Device>>,
        /// 0 for OUT, 1 for IN.
        n: usize,
    }

    impl Pipe for FakePipe {
        fn submit(&mut self, buffer: Buffer) {
            let mut d = self.device.borrow_mut();
            let len = if self.n == 0 {
                buffer.len()
            } else {
                buffer.requested_len()
            };
            d.log.push(format!("submit {} {len}", NAMES[self.n]));
            d.queue[self.n].push_back((len, false));
        }

        fn pending(&self) -> usize {
            self.device.borrow().queue[self.n].len()
        }

        fn wait_next_complete(&mut self, _: Duration) -> Option<Completion> {
            let mut d = self.device.borrow_mut();
            let n = self.n;
            let &(len, cancelled) = d.queue[n].front().expect("nusb panics: nothing queued");
            let (actual_len, status, data) = if cancelled {
                if d.stuck {
                    return None;
                }
                (0, Err(TransferError::Cancelled), Vec::new())
            } else {
                match d.script[n].front().cloned() {
                    None | Some(Then::Late) => return None,
                    Some(Then::Done(data)) => {
                        assert!(data.len() <= len, "{} bytes for {len}", data.len());
                        (data.len(), Ok(()), data)
                    }
                    Some(Then::Sent) => (len, Ok(()), Vec::new()),
                    Some(Then::Took(sent)) => (sent, Ok(()), Vec::new()),
                    Some(Then::Fails(e)) => (0, Err(e), Vec::new()),
                }
            };
            if !cancelled {
                d.script[n].pop_front();
            }
            d.queue[n].pop_front();
            Some(Completion {
                buffer: Buffer::from(data),
                actual_len,
                status,
            })
        }

        fn cancel_all(&mut self) {
            let mut d = self.device.borrow_mut();
            let n = self.n;
            d.log.push(format!("cancel {}", NAMES[n]));
            for transfer in d.queue[n].iter_mut() {
                transfer.1 = true;
            }
            // The transfer that was late is the one cancelled first.
            if matches!(d.script[n].front(), Some(Then::Late)) {
                d.script[n].pop_front();
            }
        }

        fn clear_halt(&mut self) {
            let mut d = self.device.borrow_mut();
            assert!(
                d.queue[self.n].is_empty(),
                "clear_halt with transfers queued"
            );
            d.log.push(format!("clear halt {}", NAMES[self.n]));
        }

        fn max_packet_size(&self) -> usize {
            512
        }
    }

    impl Drop for FakePipe {
        fn drop(&mut self) {
            let mut d = self.device.borrow_mut();
            d.open -= 1;
            d.queue[self.n].clear();
        }
    }

    impl Port for FakePort {
        type OutPipe = FakePipe;
        type InPipe = FakePipe;

        fn endpoints(&self) -> std::result::Result<(FakePipe, FakePipe), String> {
            let mut d = self.0.borrow_mut();
            assert_eq!(d.open, 0, "endpoints opened twice");
            d.open = 2;
            d.log.push("open".into());
            let pipe = |n| FakePipe {
                device: self.0.clone(),
                n,
            };
            Ok((pipe(0), pipe(1)))
        }

        fn select_interface(&self) -> std::result::Result<(), String> {
            let mut d = self.0.borrow_mut();
            // nusb refuses with Busy: the endpoints would not start over.
            assert_eq!(d.open, 0, "SET_INTERFACE with endpoints open");
            d.log.push("set interface".into());
            if d.refuses_set_interface {
                Err("stalled".into())
            } else {
                Ok(())
            }
        }

        fn request_reset(&self) -> std::result::Result<(), TransferError> {
            let mut d = self.0.borrow_mut();
            d.log.push("reset request".into());
            d.reset_error.map_or(Ok(()), Err)
        }
    }

    fn link(device: Device) -> (UsbLink<FakePort>, Rc<RefCell<Device>>) {
        let device = Rc::new(RefCell::new(device));
        let mut link = UsbLink::new(FakePort(device.clone())).unwrap();
        link.drain_timeout = Duration::from_millis(50);
        device.borrow_mut().log.clear();
        (link, device)
    }

    fn script(device: &Rc<RefCell<Device>>, n: usize, then: impl IntoIterator<Item = Then>) {
        device.borrow_mut().script[n].extend(then);
    }

    fn log(device: &Rc<RefCell<Device>>) -> Vec<String> {
        std::mem::take(&mut device.borrow_mut().log)
    }

    const T: Duration = Duration::from_secs(1);

    #[test]
    fn queue_of_a_read() {
        let (mut link, device) = link(Device::default());
        // A header: one transfer of a packet.
        script(&device, 1, [Then::Done(vec![1; 16])]);
        assert_eq!(link.receive(512, 0, T).unwrap(), vec![1; 16]);
        assert_eq!(log(&device), ["submit IN 512"]);

        // Six blocks: four queued at once, then one more after each, as
        // long as blocks are left.
        let size = 135_680;
        script(&device, 1, (0..6).map(|n| Then::Done(vec![n; 135_184])));
        for n in 0..6u8 {
            let ahead = 5 - n as usize;
            assert_eq!(link.receive(size, ahead, T).unwrap()[0], n);
        }
        let submitted = log(&device);
        assert_eq!(submitted.len(), 6);
        assert!(submitted.iter().all(|s| *s == format!("submit IN {size}")));
        assert_eq!(device.borrow().queue[1].len(), 0, "nothing left queued");

        // While transfers of one size are queued, no other size.
        script(&device, 1, [Then::Done(vec![7; 100])]);
        assert_eq!(link.receive(size, 2, T).unwrap(), vec![7; 100]);
        let e = link.receive(512, 0, T).unwrap_err().to_string();
        assert!(e.contains("another size"), "{e}");
        let e = link.receive(1000, 0, T).unwrap_err().to_string();
        assert!(e.contains("whole number of USB packets"), "{e}");
    }

    #[test]
    fn timeout_and_stall_on_in() {
        let (mut link, device) = link(Device::default());
        script(&device, 1, [Then::Late]);
        let e = link.receive(512, 3, T).unwrap_err().to_string();
        assert!(e.contains("no answer from the helper within 1 s"), "{e}");
        // All four were cancelled and came back; the endpoint is usable.
        assert_eq!(
            log(&device)[4..],
            ["cancel IN".to_owned()],
            "after 4 submits"
        );
        assert_eq!(device.borrow().queue[1].len(), 0);
        script(&device, 1, [Then::Done(vec![2; 16])]);
        assert_eq!(link.receive(512, 0, T).unwrap(), vec![2; 16]);

        // A stall: the queue is dropped, then the halt cleared.
        log(&device);
        script(&device, 1, [Then::Fails(TransferError::Stall)]);
        let e = link.receive(512, 1, T).unwrap_err().to_string();
        assert!(e.contains("reading from the helper"), "{e}");
        assert_eq!(
            log(&device),
            [
                "submit IN 512",
                "submit IN 512",
                "cancel IN",
                "clear halt IN"
            ]
        );
    }

    /// A pulled cable is named as such, in each of the ways the system may
    /// report it, and without notes about the parts that fail because of it.
    #[test]
    fn pulled_cable() {
        for gone in [
            TransferError::Disconnected,
            TransferError::Unknown(0xe000_02ed),
        ] {
            let (mut link, device) = link(Device {
                refuses_set_interface: true,
                reset_error: Some(gone),
                ..Device::default()
            });
            script(&device, 0, [Then::Fails(gone)]);
            script(&device, 1, [Then::Fails(gone)]);
            for e in [
                link.send(&[1; 16]).unwrap_err(),
                link.receive(512, 0, T).unwrap_err(),
                link.start_over().unwrap_err(),
            ] {
                let e = e.to_string();
                assert!(e.contains("no longer answers on USB (cable"), "{e}");
                assert!(!e.contains("SET_INTERFACE"), "{e}");
            }
        }
        // Any other error keeps its number, for a search.
        let e = transfer_error("reading", TransferError::Unknown(0xe000_02d8));
        assert!(e.starts_with("reading: unknown ("), "{e}");
    }

    #[test]
    fn transfers_that_never_come_back() {
        let (mut link, device) = link(Device {
            stuck: true,
            ..Device::default()
        });
        script(&device, 1, [Then::Late]);
        assert!(link.receive(512, 0, T).is_err());
        // Out of step from now on; the reset request still goes out, so the
        // helper stops sending.
        for e in [
            link.send(&[0; 16]).unwrap_err(),
            link.receive(512, 0, T).unwrap_err(),
            link.reset().unwrap_err(),
        ] {
            assert!(e.to_string().contains("out of step"), "{e}");
        }
        assert_eq!(
            log(&device),
            ["submit IN 512", "cancel IN", "reset request"]
        );
    }

    /// The same when only the reset finds that transfers don't come back: the
    /// next blocks of a read, which stay queued after the first one came.
    #[test]
    fn reset_with_stuck_transfers() {
        let (mut link, device) = link(Device {
            stuck: true,
            ..Device::default()
        });
        script(&device, 1, [Then::Done(vec![1; 100])]);
        link.receive(1024, 1, T).unwrap();
        log(&device);
        let e = link.reset().unwrap_err().to_string();
        assert!(e.contains("out of step"), "{e}");
        // The endpoints are not started over, but the helper is told.
        assert_eq!(log(&device), ["cancel IN", "reset request"]);
    }

    #[test]
    fn sending() {
        let (mut link, device) = link(Device::default());
        script(
            &device,
            0,
            [
                Then::Sent,
                Then::Took(10),
                Then::Fails(TransferError::Stall),
                Then::Late,
                Then::Sent,
            ],
        );
        link.send(&[1; 16]).unwrap();
        let e = link.send(&[1; 16]).unwrap_err().to_string();
        assert!(e.contains("took 10 of 16 bytes"), "{e}");
        let e = link.send(&[1; 16]).unwrap_err().to_string();
        assert!(e.contains("sending to the helper"), "{e}");
        let e = link.send(&[1; 16]).unwrap_err().to_string();
        assert!(e.contains("did not take what prime sent"), "{e}");
        link.send(&[1; 16]).unwrap();
        assert_eq!(
            log(&device),
            [
                "submit OUT 16",
                "submit OUT 16",
                "submit OUT 16",
                "clear halt OUT",
                "submit OUT 16",
                "cancel OUT",
                "submit OUT 16"
            ]
        );
    }

    #[test]
    fn reset_starts_the_endpoints_over() {
        let (mut link, device) = link(Device::default());
        // Two blocks of a read queued, the first one came.
        script(&device, 1, [Then::Done(vec![1; 100])]);
        link.receive(1024, 1, T).unwrap();
        log(&device);
        link.reset().unwrap();
        // Drop the queue, close the endpoints, SET_INTERFACE, open them
        // again, clear their halts, and only then the reset request.
        assert_eq!(
            log(&device),
            [
                "cancel IN",
                "set interface",
                "open",
                "clear halt OUT",
                "clear halt IN",
                "reset request"
            ]
        );
        // The endpoints work: a transfer of another size is fine now.
        script(&device, 1, [Then::Done(vec![3; 16])]);
        assert_eq!(link.receive(512, 0, T).unwrap(), vec![3; 16]);

        // A helper that refuses SET_INTERFACE: the halts are still cleared.
        device.borrow_mut().refuses_set_interface = true;
        log(&device);
        let notes = link.start_over().unwrap();
        assert_eq!(notes.len(), 1, "{notes:?}");
        assert!(notes[0].contains("SET_INTERFACE did not work (stalled)"));
        assert_eq!(
            log(&device),
            [
                "set interface",
                "open",
                "clear halt OUT",
                "clear halt IN",
                "reset request"
            ]
        );

        // A helper that refuses the reset request still answers.
        device.borrow_mut().reset_error = Some(TransferError::Stall);
        let notes = link.start_over().unwrap();
        assert_eq!(notes.len(), 2, "{notes:?}");
        assert!(notes[1].contains("refused the reset request"));
        link.reset().unwrap();
        device.borrow_mut().refuses_set_interface = false;
        device.borrow_mut().reset_error = None;
        assert!(link.start_over().unwrap().is_empty());
    }
}
