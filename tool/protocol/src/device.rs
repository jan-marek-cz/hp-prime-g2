//! The helper's side: [`serve`] answers commands until it is told to restart.
//!
//! The helper binary brings the drivers: [`Link`] (USB), [`RawNand`] (the NAND
//! controller) and [`Ui`] (the screen). Here they are traits, so that the
//! whole command loop is tested on the computer with fakes.

use crate::{
    COMMAND_LEN, Command, Crc32, HEADER_LEN, Header, INFO_LEN, Info, Status, TRAILER_LEN, Trailer,
};

/// Why a transfer did not happen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkError {
    /// The computer sent [`crate::REQUEST_RESET`], or reset the bus, or
    /// changed the configuration: the current command is over.
    Reset,
    /// The cable was pulled (or never plugged in).
    Disconnected,
}

/// The USB connection to the computer.
#[allow(async_fn_in_trait)]
pub trait Link {
    /// Waits for the next transfer from the computer on [`crate::EP_OUT`]
    /// and copies it to `buf`. Returns its length; a longer transfer is cut
    /// to `buf.len()`, and [`serve`] treats that as a bad command.
    async fn receive(&mut self, buf: &mut [u8]) -> Result<usize, LinkError>;

    /// Sends `data` on [`crate::EP_IN`] as one transfer that ends with a
    /// short packet (zero-length if `data.len()` is a multiple of the packet
    /// size), and returns when the computer has taken all of it. `data` is
    /// always inside the buffer that was given to [`serve`], so the driver
    /// can hand it to the USB controller's DMA as it is.
    async fn send(&mut self, data: &[u8]) -> Result<(), LinkError>;
}

/// An error code of the NAND driver, not 0. The driver documents its codes;
/// they reach the computer in [`Trailer::status`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NandError(pub u16);

/// The NAND, read without the ECC.
#[allow(async_fn_in_trait)]
pub trait RawNand {
    /// Reads page `page` (counted from the start of the chip) raw: its data
    /// and spare bytes, in the order they are on the chip. `buf.len()` is
    /// [`crate::Geometry::raw_page`]. `buf` is inside the buffer that was
    /// given to [`serve`], so the driver can let its DMA write there.
    async fn read_page(&mut self, page: u32, buf: &mut [u8]) -> Result<(), NandError>;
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

/// Answers commands. `buffer` holds every reply before it is sent, so the
/// helper puts it where both DMA engines can reach it; it must hold
/// [`crate::Geometry::chunk`] bytes for the NAND in `info` (at least
/// [`HEADER_LEN`] + [`INFO_LEN`] if there is no NAND).
pub async fn serve<L: Link, N: RawNand, U: Ui>(
    link: &mut L,
    nand: &mut N,
    ui: &mut U,
    info: &Info,
    buffer: &mut [u8],
) -> Finish {
    let mut received = [0u8; COMMAND_LEN + 1];
    loop {
        ui.event(Event::Waiting);
        let length = match link.receive(&mut received).await {
            Ok(length) => length,
            Err(_) => continue,
        };
        let result = match Command::decode(&received[..length]) {
            Ok(Command::Info) => {
                buffer[..HEADER_LEN].copy_from_slice(
                    &Header {
                        status: Status::Ok,
                        length: INFO_LEN as u32,
                    }
                    .encode(),
                );
                buffer[HEADER_LEN..HEADER_LEN + INFO_LEN].copy_from_slice(&info.encode());
                let sent = link.send(&buffer[..HEADER_LEN + INFO_LEN]).await;
                if sent.is_ok() {
                    ui.event(Event::Info);
                }
                sent
            }
            Ok(Command::ReadBlocks { first, count }) => {
                match check_read(info, buffer.len(), first, count) {
                    Ok(length) => match send_header(link, buffer, Status::Ok, length).await {
                        Ok(()) => read_blocks(link, nand, ui, info, buffer, first, count).await,
                        Err(error) => Err(error),
                    },
                    Err(status) => refuse(link, ui, buffer, status).await,
                }
            }
            Ok(Command::Restart) => {
                if send_header(link, buffer, Status::Ok, 0).await.is_ok() {
                    ui.event(Event::Restart);
                    return Finish::Restart;
                }
                Ok(())
            }
            Err(_) => refuse(link, ui, buffer, Status::BadCommand).await,
        };
        if let Err(error) = result {
            ui.event(Event::LinkLost(error));
        }
    }
}

/// The reply length for a read, or why it is refused.
fn check_read(info: &Info, buffer: usize, first: u32, count: u32) -> Result<u32, Status> {
    let geometry = info.geometry;
    if info.nand_error != 0 || !geometry.is_known() {
        return Err(Status::NoNand);
    }
    if buffer < geometry.chunk() || buffer < HEADER_LEN + INFO_LEN {
        return Err(Status::Internal);
    }
    let end = first.checked_add(count);
    if count == 0 || end.is_none_or(|end| end > geometry.blocks) {
        return Err(Status::OutOfRange);
    }
    u32::try_from(geometry.chunk() as u64 * count as u64).map_err(|_| Status::OutOfRange)
}

async fn send_header<L: Link>(
    link: &mut L,
    buffer: &mut [u8],
    status: Status,
    length: u32,
) -> Result<(), LinkError> {
    buffer[..HEADER_LEN].copy_from_slice(&Header { status, length }.encode());
    link.send(&buffer[..HEADER_LEN]).await
}

async fn refuse<L: Link, U: Ui>(
    link: &mut L,
    ui: &mut U,
    buffer: &mut [u8],
    status: Status,
) -> Result<(), LinkError> {
    ui.event(Event::Refused(status));
    send_header(link, buffer, status, 0).await
}

async fn read_blocks<L: Link, N: RawNand, U: Ui>(
    link: &mut L,
    nand: &mut N,
    ui: &mut U,
    info: &Info,
    buffer: &mut [u8],
    first: u32,
    count: u32,
) -> Result<(), LinkError> {
    let geometry = info.geometry;
    let (raw_page, raw_block) = (geometry.raw_page(), geometry.raw_block());
    for block in first..first + count {
        let mut status = 0;
        let mut crc = Crc32::new();
        for n in 0..geometry.pages_per_block {
            let page = &mut buffer[n as usize * raw_page..][..raw_page];
            if let Err(NandError(code)) = nand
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
        buffer[raw_block..raw_block + TRAILER_LEN].copy_from_slice(&trailer.encode());
        link.send(&buffer[..raw_block + TRAILER_LEN]).await?;
        if status != 0 {
            ui.event(Event::ReadError { block, status });
        }
        ui.event(Event::Read {
            block,
            first,
            count,
        });
    }
    Ok(())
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
mod tests {
    use super::*;
    use crate::{Geometry, VERSION, crc32};
    use std::collections::VecDeque;
    use std::pin::pin;
    use std::task::{Context, Poll, Waker};

    /// Polls until done; the fakes below never wait.
    fn block_on<F: Future>(future: F) -> F::Output {
        let mut future = pin!(future);
        let mut context = Context::from_waker(Waker::noop());
        loop {
            if let Poll::Ready(output) = future.as_mut().poll(&mut context) {
                return output;
            }
        }
    }

    struct FakeLink {
        incoming: VecDeque<Result<Vec<u8>, LinkError>>,
        sent: Vec<Vec<u8>>,
        /// Fail the send with this number (0-based) with Reset.
        fail_send: Option<usize>,
        sends: usize,
    }

    impl Link for FakeLink {
        async fn receive(&mut self, buf: &mut [u8]) -> Result<usize, LinkError> {
            let data = self
                .incoming
                .pop_front()
                .expect("serve asked for a command after the last one")?;
            let n = data.len().min(buf.len());
            buf[..n].copy_from_slice(&data[..n]);
            Ok(n)
        }

        async fn send(&mut self, data: &[u8]) -> Result<(), LinkError> {
            let n = self.sends;
            self.sends += 1;
            if self.fail_send == Some(n) {
                return Err(LinkError::Reset);
            }
            self.sent.push(data.to_vec());
            Ok(())
        }
    }

    /// Page `p` holds `p` as bytes, and page `bad` can't be read.
    struct FakeNand {
        bad: Option<u32>,
        reads: Vec<u32>,
    }

    impl RawNand for FakeNand {
        async fn read_page(&mut self, page: u32, buf: &mut [u8]) -> Result<(), NandError> {
            self.reads.push(page);
            assert_eq!(buf.len(), 2112);
            if self.bad == Some(page) {
                buf.fill(0x5A);
                return Err(NandError(7));
            }
            for (i, byte) in buf.iter_mut().enumerate() {
                *byte = (page as usize * 31 + i) as u8;
            }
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

    fn info() -> Info {
        Info {
            version: VERSION,
            nand_id: [0xad, 0xdc, 0x90, 0x95, 0x56, 0, 0, 0],
            geometry: Geometry::from_id(&[0xad, 0xdc, 0x90, 0x95]).unwrap(),
            ..Info::default()
        }
    }

    fn page(page: u32) -> Vec<u8> {
        (0..2112).map(|i| (page as usize * 31 + i) as u8).collect()
    }

    fn run(
        commands: Vec<Result<Vec<u8>, LinkError>>,
        info: Info,
        bad: Option<u32>,
        fail_send: Option<usize>,
    ) -> (Finish, FakeLink, FakeNand, Events) {
        let mut link = FakeLink {
            incoming: commands.into(),
            sent: Vec::new(),
            fail_send,
            sends: 0,
        };
        let mut nand = FakeNand {
            bad,
            reads: Vec::new(),
        };
        let mut ui = Events::default();
        let mut buffer = vec![0u8; info.geometry.chunk().max(HEADER_LEN + INFO_LEN)];
        let finish = block_on(serve(&mut link, &mut nand, &mut ui, &info, &mut buffer));
        (finish, link, nand, ui)
    }

    fn command(command: Command) -> Result<Vec<u8>, LinkError> {
        Ok(command.encode().to_vec())
    }

    #[test]
    fn info_read_restart() {
        let (finish, link, nand, ui) = run(
            vec![
                command(Command::Info),
                command(Command::ReadBlocks { first: 2, count: 2 }),
                command(Command::Restart),
            ],
            info(),
            None,
            None,
        );
        assert_eq!(finish, Finish::Restart);
        assert_eq!(link.sent.len(), 1 + 1 + 2 + 1);

        let reply = &link.sent[0];
        assert_eq!(reply.len(), HEADER_LEN + INFO_LEN);
        assert_eq!(
            Header::decode(reply),
            Ok(Header {
                status: Status::Ok,
                length: INFO_LEN as u32
            })
        );
        assert_eq!(Info::decode(&reply[HEADER_LEN..]), Ok(info()));

        let header = Header::decode(&link.sent[1]).unwrap();
        assert_eq!(link.sent[1].len(), HEADER_LEN);
        assert_eq!(header.status, Status::Ok);
        assert_eq!(header.length as usize, 2 * info().geometry.chunk());
        for (n, block) in [2u32, 3].into_iter().enumerate() {
            let chunk = &link.sent[2 + n];
            assert_eq!(chunk.len(), 135_184);
            let (data, trailer) = chunk.split_at(135_168);
            for p in 0..64 {
                assert_eq!(data[p * 2112..][..2112], page(block * 64 + p as u32));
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
        assert_eq!(nand.reads, (128..256).collect::<Vec<_>>());
        assert_eq!(Header::decode(&link.sent[4]).unwrap().status, Status::Ok);
        assert_eq!(
            ui.0,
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
        let (_, link, nand, ui) = run(
            vec![
                command(Command::ReadBlocks { first: 1, count: 1 }),
                command(Command::Restart),
            ],
            info(),
            Some(64 + 5),
            None,
        );
        // The other pages are still read and sent.
        assert_eq!(nand.reads.len(), 64);
        let chunk = &link.sent[1];
        let (data, trailer) = chunk.split_at(135_168);
        assert!(data[5 * 2112..6 * 2112].iter().all(|&b| b == 0xFF));
        assert_eq!(data[6 * 2112..7 * 2112], page(64 + 6));
        let trailer = Trailer::decode(trailer).unwrap();
        assert_eq!(trailer.failed_page(), Some((5, 7)));
        assert_eq!(trailer.crc, crc32(data));
        assert!(ui.0.contains(&Event::ReadError {
            block: 1,
            status: Trailer::read_error(5, 7)
        }));
    }

    #[test]
    fn refusals() {
        let mut no_nand = info();
        no_nand.nand_error = 3;
        let cases: [(Vec<u8>, Info, Status); 6] = [
            (b"hello".to_vec(), info(), Status::BadCommand),
            (vec![0; COMMAND_LEN + 1], info(), Status::BadCommand),
            (
                Command::ReadBlocks {
                    first: 4095,
                    count: 2,
                }
                .encode()
                .to_vec(),
                info(),
                Status::OutOfRange,
            ),
            (
                Command::ReadBlocks { first: 0, count: 0 }.encode().to_vec(),
                info(),
                Status::OutOfRange,
            ),
            (
                Command::ReadBlocks {
                    first: u32::MAX,
                    count: 2,
                }
                .encode()
                .to_vec(),
                info(),
                Status::OutOfRange,
            ),
            (
                Command::ReadBlocks { first: 0, count: 1 }.encode().to_vec(),
                no_nand,
                Status::NoNand,
            ),
        ];
        for (bytes, info, status) in cases {
            let (_, link, nand, ui) =
                run(vec![Ok(bytes), command(Command::Restart)], info, None, None);
            assert!(nand.reads.is_empty());
            assert_eq!(
                Header::decode(&link.sent[0]),
                Ok(Header { status, length: 0 })
            );
            assert!(ui.0.contains(&Event::Refused(status)));
        }
        // Info still works without a NAND: it says why.
        let (_, link, _, _) = run(
            vec![command(Command::Info), command(Command::Restart)],
            no_nand,
            None,
            None,
        );
        assert_eq!(
            Info::decode(&link.sent[0][HEADER_LEN..])
                .unwrap()
                .nand_error,
            3
        );
    }

    #[test]
    fn link_lost() {
        // A reset while waiting, and one in the middle of a read (the third
        // send: the header, block 0, then block 1 fails): the read stops,
        // and the next command is answered.
        let (finish, link, nand, ui) = run(
            vec![
                Err(LinkError::Reset),
                command(Command::ReadBlocks { first: 0, count: 3 }),
                command(Command::Info),
                command(Command::Restart),
            ],
            info(),
            None,
            Some(2),
        );
        assert_eq!(finish, Finish::Restart);
        assert_eq!(nand.reads.len(), 128);
        assert_eq!(link.sent.len(), 4); // header, block 0, info, restart
        assert!(ui.0.contains(&Event::LinkLost(LinkError::Reset)));
        assert_eq!(Info::decode(&link.sent[2][HEADER_LEN..]), Ok(info()));
    }
}
