//! The os_trace relay as a log feed (syslog.md §3).

use idevice::IdeviceError;
use idevice::os_trace_relay::{LogLevel, OsTraceLog, OsTraceRelayClient};
use tokio::sync::{mpsc, oneshot};

use crate::model::link::{LogItem, RawLog, SyslogFeed};

pub const RELAY: &str = "com.apple.os_trace_relay.shim.remote";

fn level(l: LogLevel) -> &'static str {
    match l {
        LogLevel::Debug => "debug",
        LogLevel::Info => "info",
        LogLevel::Notice => "notice",
        LogLevel::Error => "error",
        LogLevel::Fault => "fault",
    }
}

pub fn raw(log: OsTraceLog) -> RawLog {
    let at = log.timestamp.and_utc();
    RawLog {
        unix_secs: at.timestamp(),
        // idevice 0.1.68 reads microseconds into the nanosecond field.
        sub: at.timestamp_subsec_nanos().min(999_999),
        pid: log.pid,
        filename: log.filename,
        image_name: log.image_name,
        level: level(log.level).to_string(),
        label: log.label.map(|l| (l.subsystem, l.category)),
        message: log.message,
    }
}

/// What one stream error means: an entry skipped, or the end.
pub fn item_of_error(e: &IdeviceError) -> LogItem {
    let text = e.to_string();
    match e {
        IdeviceError::UnexpectedResponse(_) if !text.contains("leading byte") => LogItem::Unparsed,
        _ => LogItem::End(text),
    }
}

/// Read the relay in its own task until it ends or the reset is asked.
pub fn feed(mut receiver: idevice::os_trace_relay::OsTraceRelayReceiver) -> SyslogFeed {
    let (tx, rx) = mpsc::channel(4096);
    let (reset_tx, mut reset_rx) = oneshot::channel::<()>();
    let (done_tx, done_rx) = oneshot::channel::<()>();
    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = &mut reset_rx => break,
                next = receiver.next() => {
                    let item = match next {
                        Ok(log) => LogItem::Entry(raw(log)),
                        Err(e) => item_of_error(&e),
                    };
                    let end = matches!(item, LogItem::End(_));
                    if tx.send(item).await.is_err() || end {
                        break;
                    }
                }
            }
        }
        // Dropping the receiver closes the relay connection.
        drop(receiver);
        let _ = done_tx.send(());
    });
    SyslogFeed { rx, reset: reset_tx, reset_done: done_rx }
}

/// Start the trace on a connected client (12 s).
pub async fn start(client: OsTraceRelayClient, pid: Option<u32>) -> Result<SyslogFeed, String> {
    let receiver = super::util::within(super::tunnel::STEP, client.start_trace(pid)).await?;
    Ok(feed(receiver))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stream_errors() {
        assert_eq!(item_of_error(&IdeviceError::UnexpectedResponse("bad entry".into())), LogItem::Unparsed);
        assert!(matches!(
            item_of_error(&IdeviceError::UnexpectedResponse("expected leading byte 0x02".into())),
            LogItem::End(_)
        ));
    }
}
