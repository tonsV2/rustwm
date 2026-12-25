//! `rustwmctl night-light toggle|status`: asks the running rustwm over its
//! control socket and prints the reply. The panel's night light module
//! runs it. `rustwmctl test ...` drives a headless rustwm from tests.
//!
//! A program of its own rather than arguments to `rustwm`, so a bar config
//! that is newer than the installed compositor fails with "command not
//! found" instead of starting a second compositor.

use std::{
    env,
    io::{Read, Write},
    time::Duration,
};

use anyhow::{Context, bail};
use rustwm::ipc;

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = env::args().skip(1).collect();
    let request = args.join(" ");
    match ipc::Request::parse(&request) {
        Ok(ipc::Request::SharePick(_)) => bail!("use rustwm-share-chooser"),
        Ok(_) => {}
        Err(err) => bail!("{err}\n{}", ipc::USAGE),
    }

    let mut stream = ipc::connect()?;
    let timeout = Some(Duration::from_secs(2));
    stream.set_read_timeout(timeout)?;
    stream.set_write_timeout(timeout)?;
    stream.write_all(format!("{request}\n").as_bytes())?;
    let mut reply = String::new();
    stream
        .read_to_string(&mut reply)
        .context("no reply from rustwm")?;
    let reply = reply.trim_end();
    // rustwm always answers with a line; nothing means it closed the
    // connection first, as when it gave up waiting for the request.
    if reply.is_empty() {
        bail!("rustwm closed the connection without a reply");
    }
    if let Some(error) = reply.strip_prefix(ipc::ERROR_PREFIX) {
        bail!("{error}");
    }
    println!("{reply}");
    Ok(())
}
