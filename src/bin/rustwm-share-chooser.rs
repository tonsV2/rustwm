//! Asks what to share, for xdg-desktop-portal-wlr's dmenu chooser. The portal
//! writes the monitors and windows it can share to stdin, one per line, and
//! reads the chosen line back once this has exited; no line declines. rustwm
//! shows the picker, and this passes the question and the answer on.

use std::{
    io::{self, Read, Write},
    time::Duration,
};

use anyhow::{Context, bail};
use rustwm::ipc::{self, SharePicked};

fn main() -> anyhow::Result<()> {
    let choices = io::read_to_string(io::stdin()).context("cannot read the choices")?;
    let choices: Vec<&str> = choices.lines().collect();
    let Some(kinds) = ipc::share_kinds(&choices) else {
        return Ok(());
    };

    let mut stream = ipc::connect()?;
    stream.set_write_timeout(Some(Duration::from_secs(2)))?;
    stream.write_all(format!("{}\n", kinds.request()).as_bytes())?;
    // For as long as the user takes. The connection closes if rustwm exits.
    let mut reply = String::new();
    stream
        .read_to_string(&mut reply)
        .context("no answer from rustwm")?;
    let reply = reply.trim_end();
    if let Some(error) = reply.strip_prefix(ipc::ERROR_PREFIX) {
        bail!("{error}");
    }
    let Some(picked) = SharePicked::parse(reply) else {
        bail!("rustwm closed the connection without an answer");
    };
    if picked == SharePicked::Nothing {
        return Ok(());
    }
    let line = ipc::chosen_line(&choices, &picked)
        .context("the choice is not in the portal's list, such as a window that just opened")?;
    println!("{line}");
    Ok(())
}
