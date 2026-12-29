use crate::statistics::Snapshot;
use anyhow::Result;
use chrono::{Local, SecondsFormat, Utc};
use serde::Serialize;
use std::{
    fs::{File, OpenOptions},
    io::{BufWriter, Write},
    path::{Path, PathBuf},
};

#[derive(Clone, Debug, Serialize)]
pub struct Event {
    pub utc: String,
    pub local: String,
    pub endpoint: String,
    pub kind: &'static str,
    pub seq: Option<u64>,
    pub rtt_ms: Option<f64>,
    pub jitter_ms: Option<f64>,
    pub average_ms: Option<f64>,
    pub heartbeat_interval_ms: Option<f64>,
    pub heartbeat_deviation_ms: Option<f64>,
    pub close_code: Option<u16>,
    pub dns_ms: Option<f64>,
    pub tcp_ms: Option<f64>,
    pub tls_ms: Option<f64>,
    pub upgrade_ms: Option<f64>,
    pub detail: &'static str,
}
impl Event {
    pub fn new(
        endpoint: &str,
        kind: &'static str,
        seq: Option<u64>,
        rtt_ms: Option<f64>,
        detail: &'static str,
    ) -> Self {
        let now = Utc::now();
        Self {
            utc: now.to_rfc3339_opts(SecondsFormat::Millis, true),
            local: now
                .with_timezone(&Local)
                .to_rfc3339_opts(SecondsFormat::Millis, false),
            endpoint: endpoint.into(),
            kind,
            seq,
            rtt_ms,
            jitter_ms: None,
            average_ms: None,
            heartbeat_interval_ms: None,
            heartbeat_deviation_ms: None,
            close_code: None,
            dns_ms: None,
            tcp_ms: None,
            tls_ms: None,
            upgrade_ms: None,
            detail,
        }
    }
}

struct Rotating {
    path: PathBuf,
    writer: BufWriter<File>,
    bytes: u64,
    limit: u64,
    keep: usize,
    csv: bool,
}
impl Rotating {
    fn new(path: &Path, limit: u64, keep: usize, csv: bool) -> Result<Self> {
        let path = if path.is_dir() {
            path.join(format!(
                "acstats-{}.{}",
                Utc::now().format("%Y%m%dT%H%M%S%.3fZ"),
                if csv { "csv" } else { "jsonl" }
            ))
        } else {
            path.to_owned()
        };
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)?;
        Ok(Self {
            path,
            writer: BufWriter::new(file),
            bytes: 0,
            limit,
            keep,
            csv,
        })
    }
    fn numbered(&self, index: usize) -> PathBuf {
        let mut name = self.path.as_os_str().to_os_string();
        name.push(format!(".{index}"));
        name.into()
    }
    fn write(&mut self, event: &Event) -> Result<()> {
        let bytes = if self.csv {
            let mut writer = csv::WriterBuilder::new()
                .has_headers(self.bytes == 0)
                .from_writer(Vec::new());
            writer.serialize(event)?;
            writer.into_inner()?
        } else {
            let mut bytes = serde_json::to_vec(event)?;
            bytes.push(b'\n');
            bytes
        };
        if self.bytes > 0 && self.bytes + bytes.len() as u64 > self.limit {
            self.writer.flush()?;
            for i in (1..self.keep).rev() {
                let from = self.numbered(i);
                if from.exists() {
                    std::fs::rename(from, self.numbered(i + 1))?;
                }
            }
            std::fs::rename(&self.path, self.numbered(1))?;
            self.writer = BufWriter::new(
                OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&self.path)?,
            );
            self.bytes = 0;
            return self.write(event);
        }
        self.writer.write_all(&bytes)?;
        self.bytes += bytes.len() as u64;
        Ok(())
    }
    fn flush(&mut self) -> Result<()> {
        self.writer.flush()?;
        Ok(())
    }
}

pub struct Logs(Vec<Rotating>);
impl Logs {
    pub fn new(csv: Option<&Path>, jsonl: Option<&Path>, limit: u64, keep: usize) -> Result<Self> {
        let mut logs = Vec::new();
        for (path, is_csv) in [(csv, true), (jsonl, false)] {
            if let Some(path) = path {
                logs.push(Rotating::new(path, limit, keep, is_csv)?);
            }
        }
        Ok(Self(logs))
    }
    pub fn event(&mut self, event: &Event) -> Result<()> {
        for log in &mut self.0 {
            log.write(event)?;
        }
        Ok(())
    }
    pub fn flush(&mut self) -> Result<()> {
        for log in &mut self.0 {
            log.flush()?;
        }
        Ok(())
    }
    pub fn summary(&mut self, snapshots: &[Snapshot]) -> Result<()> {
        self.flush()?;
        for log in &self.0 {
            let mut name = log.path.as_os_str().to_os_string();
            name.push(".summary.json");
            let file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(PathBuf::from(name))?;
            serde_json::to_writer_pretty(file, snapshots)?;
        }
        Ok(())
    }
}
