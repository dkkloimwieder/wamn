//! Read sign-in input from a terminal or a password pipe.

use std::{
    fs::{File, OpenOptions},
    io::{self, BufRead, BufReader, IsTerminal as _, Write as _},
};

use anyhow::{Context as _, ensure};
use rustix::termios::{LocalModes, OptionalActions, Termios, tcgetattr, tcsetattr};
use secrecy::SecretString;

pub(super) fn credentials(
    email: Option<String>,
    password_stdin: bool,
) -> anyhow::Result<(String, SecretString)> {
    let mut password = String::new();
    if password_stdin {
        let stdin = io::stdin();
        ensure!(!stdin.is_terminal(), "use a pipe with --password-stdin");
        let email = email.context("--password-stdin requires --email")?;
        let read = read_line(stdin.lock(), &mut password);
        let password = SecretString::from(password);
        read.context("read password from standard input")?;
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
    let echo = disable_echo(&terminal)?;
    write!(output, "Password: ")?;
    output.flush()?;
    let result = read_line(&mut input, &mut password);
    let password = SecretString::from(password);
    drop(echo);
    writeln!(output)?;
    result.context("read password from the terminal")?;
    Ok((email, password))
}

fn read_line(mut input: impl BufRead, value: &mut String) -> io::Result<()> {
    if input.read_line(value)? == 0 {
        return Err(io::Error::from(io::ErrorKind::UnexpectedEof));
    }
    if value.ends_with('\n') {
        value.pop();
        if value.ends_with('\r') {
            value.pop();
        }
    }
    Ok(())
}

struct TerminalEcho<'a> {
    terminal: &'a File,
    original: Termios,
}

fn disable_echo(terminal: &File) -> anyhow::Result<TerminalEcho<'_>> {
    let original = tcgetattr(terminal).context("read terminal mode")?;
    let mut hidden = original.clone();
    hidden
        .local_modes
        .remove(LocalModes::ECHO | LocalModes::ECHONL);
    tcsetattr(terminal, OptionalActions::Flush, &hidden).context("turn off terminal echo")?;
    Ok(TerminalEcho { terminal, original })
}

impl Drop for TerminalEcho<'_> {
    fn drop(&mut self) {
        let _ = tcsetattr(self.terminal, OptionalActions::Flush, &self.original);
    }
}
