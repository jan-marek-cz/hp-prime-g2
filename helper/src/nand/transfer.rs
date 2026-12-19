//! The NAND commands, the steps of a DMA chain, and how each step moves its
//! bytes: which way, and how the GPMI sends them. The one place that decides
//! whether a byte goes to the chip as a command (CLE), an address (ALE) or
//! data (`PLAN.md` rule 9). No hardware here, so that the tests run on the
//! computer (`tool/helper-tests`).

use super::registers::{
    CMD_COMMAND_DMA_READ, CMD_COMMAND_DMA_WRITE, gpmi_ctrl0_command, gpmi_ctrl0_read,
    gpmi_ctrl0_write,
};

/// The NAND commands of this driver, all of them: a byte goes out as a
/// command (with CLE) only from here. The chip has undocumented commands
/// that lock parts of it for good; none of those is here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Opcode {
    Reset = 0xFF,
    /// Followed by address 0x00.
    ReadId = 0x90,
    ReadStatus = 0x70,
    /// Followed by 2 column and 3 row (page) address bytes.
    Read = 0x00,
    /// After `Read`: the chip loads the page, busy for up to 25 µs (tR).
    ReadStart = 0x30,
    /// Followed by 2 column and 3 row address bytes, then the page's bytes.
    Program = 0x80,
    /// After `Program`: the chip programs the page, busy for up to 700 µs
    /// (tPROG). Refused while WP# is low.
    ProgramStart = 0x10,
    /// Followed by the 3 row bytes of the block's first page.
    Erase = 0x60,
    /// After `Erase`: the chip erases the block, busy for up to 10 ms
    /// (tBERS). Refused while WP# is low.
    EraseStart = 0xD0,
}

/// One descriptor of a chain (`dma::run`).
pub enum Step<'a> {
    /// Sends `Opcode` with CLE, then the address bytes with ALE.
    Command(Opcode, &'a [u8]),
    /// Reads `buf.len()` bytes from the chip into `buf`. It has to lie in the
    /// uncached `.dma` section (`dma::holds`): the DMA goes past the cache.
    Read(&'a mut [u8]),
    /// Sends the bytes of `data` to the chip as data, with neither CLE nor
    /// ALE: PROGRAM's page. It has to lie in `.dma` as well.
    Write(&'a [u8]),
    /// Reads that many bytes into the driver's own buffer, see `dma::reply`.
    Reply(u16),
}

impl Step<'_> {
    /// What the step does with its bytes.
    pub fn kind(&self) -> Kind {
        match self {
            Step::Command(..) => Kind::Command,
            Step::Read(_) => Kind::Read,
            Step::Write(_) => Kind::Write,
            Step::Reply(_) => Kind::Reply,
        }
    }

    /// How many bytes it moves: for a command, its opcode and address
    /// bytes.
    pub fn count(&self) -> u32 {
        match self {
            Step::Command(_, address) => 1 + address.len() as u32,
            Step::Read(buf) => buf.len() as u32,
            Step::Write(data) => data.len() as u32,
            Step::Reply(length) => u32::from(*length),
        }
    }

    /// The direction of its descriptor and its GPMI CTRL0 word.
    pub fn transfer(&self) -> (u32, u32) {
        transfer(self.kind(), self.count())
    }
}

/// What a step of a chain does with its bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// A command byte (CLE), then its address bytes (ALE).
    Command,
    /// Data from the chip into the caller's buffer: a page.
    Read,
    /// Data to the chip, with neither CLE nor ALE: PROGRAM's page.
    Write,
    /// Data from the chip into the driver's own buffer: READ ID, READ
    /// STATUS.
    Reply,
}

/// The direction of the descriptor (the DMA's view: `CMD_COMMAND_DMA_READ`
/// reads memory and sends it) and the GPMI CTRL0 word, for a step that moves
/// `count` bytes.
pub const fn transfer(kind: Kind, count: u32) -> (u32, u32) {
    match kind {
        Kind::Command => (CMD_COMMAND_DMA_READ, gpmi_ctrl0_command(count)),
        Kind::Read | Kind::Reply => (CMD_COMMAND_DMA_WRITE, gpmi_ctrl0_read(count)),
        Kind::Write => (CMD_COMMAND_DMA_READ, gpmi_ctrl0_write(count)),
    }
}

#[cfg(test)]
mod tests {
    use super::super::registers::{
        GPMI_CTRL0_ADDRESS_INCREMENT, GPMI_CTRL0_ADDRESS_MASK, GPMI_CTRL0_COMMAND_MODE_READ,
    };
    use super::*;

    const KINDS: [Kind; 4] = [Kind::Command, Kind::Read, Kind::Write, Kind::Reply];

    const OPCODES: [Opcode; 9] = [
        Opcode::Reset,
        Opcode::ReadId,
        Opcode::ReadStatus,
        Opcode::Read,
        Opcode::ReadStart,
        Opcode::Program,
        Opcode::ProgramStart,
        Opcode::Erase,
        Opcode::EraseStart,
    ];

    /// The byte each opcode must be. A match without a wildcard: an opcode
    /// added to [`Opcode`] does not compile until its byte is written here
    /// on purpose (and the opcode added to `OPCODES`).
    const fn expected(opcode: Opcode) -> u8 {
        match opcode {
            Opcode::Reset => 0xFF,
            Opcode::ReadId => 0x90,
            Opcode::ReadStatus => 0x70,
            Opcode::Read => 0x00,
            Opcode::ReadStart => 0x30,
            Opcode::Program => 0x80,
            Opcode::ProgramStart => 0x10,
            Opcode::Erase => 0x60,
            Opcode::EraseStart => 0xD0,
        }
    }

    /// Rule 9: the bytes the driver may send with CLE are these, the ones
    /// Linux sent to the G2's chip; none of the chip's undocumented ones.
    #[test]
    fn known_commands_only() {
        let bytes = OPCODES.map(|opcode| opcode as u8);
        assert_eq!(
            bytes,
            [0xFF, 0x90, 0x70, 0x00, 0x30, 0x80, 0x10, 0x60, 0xD0]
        );
        for opcode in OPCODES {
            assert_eq!(opcode as u8, expected(opcode), "{opcode:?}");
        }
    }

    /// Rule 9: only a command step sends with CLE (and ALE), whatever the
    /// opcode; a page goes out as data.
    #[test]
    fn steps() {
        let mut page = [0u8; 2112];
        let address = [0, 0, 0xC0, 0x2F, 0x01];
        for opcode in OPCODES {
            for bytes in [&[][..], &[0x00], &address] {
                let step = Step::Command(opcode, bytes);
                assert_eq!(step.kind(), Kind::Command);
                assert_eq!(step.count(), 1 + bytes.len() as u32);
                assert_eq!(step.transfer(), transfer(Kind::Command, step.count()));
            }
        }
        let write = Step::Write(&page);
        assert_eq!((write.kind(), write.count()), (Kind::Write, 2112));
        assert_eq!(write.transfer(), (CMD_COMMAND_DMA_READ, 0x0080_0840));
        let reply = Step::Reply(8);
        assert_eq!((reply.kind(), reply.count()), (Kind::Reply, 8));
        let read = Step::Read(&mut page);
        assert_eq!((read.kind(), read.count()), (Kind::Read, 2112));
        assert_eq!(read.transfer(), (CMD_COMMAND_DMA_WRITE, 0x0180_0840));
    }

    /// Rule 9: only a command step sends with CLE or ALE. The chip has
    /// undocumented commands that lock it for good: a data byte sent with
    /// CLE would be taken for one.
    #[test]
    fn only_commands_with_cle() {
        for kind in KINDS {
            for count in [1, 6, 2112] {
                let (direction, ctrl0) = transfer(kind, count);
                let latched = ctrl0 & (GPMI_CTRL0_ADDRESS_MASK | GPMI_CTRL0_ADDRESS_INCREMENT) != 0;
                assert_eq!(latched, kind == Kind::Command, "{kind:?} {count}");
                // Bytes go to the chip for commands and PROGRAM's page only.
                let to_chip = direction == CMD_COMMAND_DMA_READ;
                assert_eq!(
                    to_chip,
                    matches!(kind, Kind::Command | Kind::Write),
                    "{kind:?} {count}"
                );
                assert!(to_chip || direction == CMD_COMMAND_DMA_WRITE);
                // The GPMI reads from the chip exactly when the DMA writes
                // to memory.
                let reads = ctrl0 & GPMI_CTRL0_COMMAND_MODE_READ != 0;
                assert_eq!(reads, !to_chip, "{kind:?} {count}");
                // The GPMI moves as many bytes as the DMA.
                assert_eq!(ctrl0 & 0xFFFF, count, "{kind:?} {count}");
            }
        }
        // As Linux and U-Boot did on the G2.
        assert_eq!(
            transfer(Kind::Write, 2112),
            (CMD_COMMAND_DMA_READ, 0x0080_0840)
        );
        assert_eq!(
            transfer(Kind::Read, 2112),
            (CMD_COMMAND_DMA_WRITE, 0x0180_0840)
        );
        assert_eq!(
            transfer(Kind::Command, 6),
            (CMD_COMMAND_DMA_READ, 0x0083_0006)
        );
    }
}
