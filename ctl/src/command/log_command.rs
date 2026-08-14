use std::{
    fs::File,
    io::{
        Read,
        Seek,
        SeekFrom,
    },
    time::Duration,
};

use anyhow::{
    Context,
    Result,
};
use clap::Parser;

use crate::Dirs;

/// Print the log lines of a service.
///
/// rinit logs every service's stdout/stderr into a single rotating log file,
/// tagging each line with the service name. This filters that file down to
/// the lines belonging to one service.
#[derive(Parser)]
pub struct LogCommand {
    service: String,
    /// Number of lines to show
    #[clap(short = 'n', long, default_value_t = 50)]
    lines: usize,
    /// Keep printing new log lines as they are appended
    #[clap(short = 'f', long)]
    follow: bool,
}

impl LogCommand {
    pub async fn run(
        self,
        config: Dirs,
    ) -> Result<()> {
        let log_file = config.logdir.join("rinit_rCURRENT.log");
        let prefix = format!("[{}] [", self.service);

        let content = std::fs::read_to_string(&log_file)
            .with_context(|| format!("unable to open log file {log_file:?}"))?;
        let matching: Vec<&str> = content.lines().filter(|line| line.contains(&prefix)).collect();
        let start = matching.len().saturating_sub(self.lines);
        for line in &matching[start..] {
            println!("{line}");
        }

        if self.follow {
            let mut pos = content.len() as u64;
            loop {
                tokio::time::sleep(Duration::from_millis(500)).await;
                let Ok(metadata) = std::fs::metadata(&log_file) else {
                    continue;
                };
                let len = metadata.len();
                if len < pos {
                    // The log file was rotated or truncated since our last read
                    pos = 0;
                }
                if len == pos {
                    continue;
                }
                let mut file = File::open(&log_file)
                    .with_context(|| format!("unable to open log file {log_file:?}"))?;
                file.seek(SeekFrom::Start(pos))?;
                let mut new_content = String::new();
                file.read_to_string(&mut new_content)?;
                pos = len;
                for line in new_content.lines().filter(|line| line.contains(&prefix)) {
                    println!("{line}");
                }
            }
        }

        Ok(())
    }
}
