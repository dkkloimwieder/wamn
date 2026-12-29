//! Read sign-in input from a terminal or a password pipe.

use std::{
    fs::{File, OpenOptions},
    io::{self, BufRead, BufReader, IsTerminal as _, Read, Write as _},
};

use anyhow::{Context as _, bail, ensure};
use rustix::io::retry_on_intr;
use rustix::termios::{
    LocalModes, OptionalActions, SpecialCodeIndex, Termios, tcgetattr, tcsetattr,
};
use secrecy::SecretString;

const CTRL_C: u8 = 0x03;

pub(super) fn credentials(
    email: Option<String>,
    password_stdin: bool,
) -> anyhow::Result<(String, SecretString)> {
    if password_stdin {
        let stdin = io::stdin();
        ensure!(!stdin.is_terminal(), "use a pipe with --password-stdin");
        let email = email.context("--password-stdin requires --email")?;
        let password =
            read_piped_password(stdin.lock()).context("read password from standard input")?;
        return Ok((email, password));
    }

    let terminal = OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/tty")
        .context("open the terminal or use --email and --password-stdin")?;
    let mut output = &terminal;
    let mut input = BufReader::new(&terminal);
    let email = if let Some(email) = email {
        email
    } else {
        write!(output, "Email: ")?;
        output.flush()?;
        let mut email = String::new();
        read_line(&mut input, &mut email).context("read email from the terminal")?;
        email
    };
    let mode = password_mode(&terminal)?;
    write!(output, "Password: ")?;
    output.flush()?;
    let password = read_terminal_password(input, &mode);
    drop(mode);
    let newline = writeln!(output);
    let password = password?;
    newline?;
    Ok((email, password))
}

fn read_piped_password(mut input: impl Read) -> io::Result<SecretString> {
    let mut password = String::new();
    let result = input.read_to_string(&mut password);
    strip_line_ending(&mut password);
    let password = SecretString::from(password);
    if result? == 0 {
        return Err(io::Error::from(io::ErrorKind::UnexpectedEof));
    }
    Ok(password)
}

fn read_terminal_password(
    input: impl BufRead,
    mode: &PasswordMode<'_>,
) -> anyhow::Result<SecretString> {
    let interrupt = mode.original.special_codes[SpecialCodeIndex::VINTR];
    let mut password = Vec::new();
    for byte in input.bytes() {
        let byte = byte.context("read password from the terminal")?;
        if byte == CTRL_C || (interrupt != 0 && byte == interrupt) {
            bail!("sign-in cancelled");
        }
        password.push(byte);
        if byte == b'\n' {
            break;
        }
    }
    if password.is_empty() {
        return Err(io::Error::from(io::ErrorKind::UnexpectedEof))
            .context("read password from the terminal");
    }
    let mut password = String::from_utf8(password)
        .map_err(|error| error.utf8_error())
        .context("read password from the terminal")?;
    strip_line_ending(&mut password);
    Ok(SecretString::from(password))
}

fn read_line(mut input: impl BufRead, value: &mut String) -> io::Result<()> {
    if input.read_line(value)? == 0 {
        return Err(io::Error::from(io::ErrorKind::UnexpectedEof));
    }
    strip_line_ending(value);
    Ok(())
}

fn strip_line_ending(value: &mut String) {
    if let Some(line) = value
        .strip_suffix("\r\n")
        .or_else(|| value.strip_suffix('\n'))
    {
        value.truncate(line.len());
    }
}

struct PasswordMode<'a> {
    terminal: &'a File,
    original: Termios,
}

fn password_mode(terminal: &File) -> anyhow::Result<PasswordMode<'_>> {
    let original = tcgetattr(terminal).context("read terminal mode")?;
    let mut hidden = original.clone();
    hidden
        .local_modes
        .remove(LocalModes::ECHO | LocalModes::ECHONL | LocalModes::ISIG);
    // Deliver an interrupt as a line terminator while preserving terminal editing.
    hidden
        .local_modes
        .insert(LocalModes::ICANON | LocalModes::IEXTEN);
    hidden.special_codes[SpecialCodeIndex::VEOL] = CTRL_C;
    hidden.special_codes[SpecialCodeIndex::VEOL2] = original.special_codes[SpecialCodeIndex::VINTR];
    tcsetattr(terminal, OptionalActions::Flush, &hidden)
        .context("set terminal mode for password input")?;
    Ok(PasswordMode { terminal, original })
}

impl Drop for PasswordMode<'_> {
    fn drop(&mut self) {
        let _ = retry_on_intr(|| tcsetattr(self.terminal, OptionalActions::Flush, &self.original));
    }
}

#[cfg(test)]
mod tests {
    use secrecy::ExposeSecret as _;

    use super::*;

    #[test]
    fn piped_password_keeps_internal_line_endings() -> anyhow::Result<()> {
        for (input, expected) in [
            ("one\ntwo", "one\ntwo"),
            ("one\r\ntwo\r\n", "one\r\ntwo"),
            ("one\n\n", "one\n"),
            ("one\r", "one\r"),
        ] {
            assert!(read_piped_password(input.as_bytes())?.expose_secret() == expected);
        }
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn terminal_interrupt_cancels_and_restores_the_mode() -> anyhow::Result<()> {
        use rustix::{
            event::{PollFd, PollFlags, Timespec, poll},
            pty::{OpenptFlags, ioctl_tiocgptpeer, openpt, unlockpt},
        };

        let flags = OpenptFlags::RDWR | OpenptFlags::NOCTTY | OpenptFlags::CLOEXEC;
        let mut input = File::from(openpt(flags)?);
        unlockpt(&input)?;
        let terminal = File::from(ioctl_tiocgptpeer(&input, flags)?);
        let mut original = tcgetattr(&terminal)?;
        original
            .local_modes
            .insert(LocalModes::ECHO | LocalModes::ISIG);
        let interrupt = 0x1d;
        original.special_codes[SpecialCodeIndex::VINTR] = interrupt;
        tcsetattr(&terminal, OptionalActions::Now, &original)?;

        for byte in [CTRL_C, interrupt] {
            let mode = password_mode(&terminal)?;
            assert!(
                !tcgetattr(&terminal)?
                    .local_modes
                    .intersects(LocalModes::ECHO | LocalModes::ISIG)
            );
            input.write_all(&[byte])?;
            let mut ready = [PollFd::new(&terminal, PollFlags::IN)];
            assert!(
                poll(
                    &mut ready,
                    Some(&Timespec {
                        tv_sec: 1,
                        tv_nsec: 0
                    })
                )? > 0
            );
            let result = read_terminal_password(BufReader::new(&terminal), &mode);
            drop(mode);
            assert!(matches!(result, Err(error) if error.to_string() == "sign-in cancelled"));
            let restored = tcgetattr(&terminal)?;
            assert_eq!(restored.local_modes, original.local_modes);
            assert_eq!(
                restored.special_codes[SpecialCodeIndex::VEOL],
                original.special_codes[SpecialCodeIndex::VEOL]
            );
            assert_eq!(
                restored.special_codes[SpecialCodeIndex::VEOL2],
                original.special_codes[SpecialCodeIndex::VEOL2]
            );
        }
        Ok(())
    }
}
