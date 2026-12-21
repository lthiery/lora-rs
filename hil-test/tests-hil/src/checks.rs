//! Verdicts on what the network heard, over the event stream of either the
//! bench harness or the simulation.

use crate::network::HarnessEvent;
use banc_host::expect::expect_matching;
use semtech_udp::DataRate;
use std::collections::BTreeSet;
use std::time::Duration;
use tokio::sync::mpsc::UnboundedReceiver;

pub type Events = UnboundedReceiver<HarnessEvent>;

/// Wait for an event matching `pred`, skipping the others.
pub async fn expect(
    events: &mut Events,
    what: &str,
    deadline: Duration,
    pred: impl FnMut(&HarnessEvent) -> bool,
) -> Result<HarnessEvent, String> {
    expect_matching(events, deadline, pred).await.map_err(|e| format!("waiting for {what}: {e}"))
}

/// Wait for the device's answer to the scripted MAC command and require it
/// to accept every part of it.
pub async fn mac_accepted(
    events: &mut Events,
    answer: &[u8],
    deadline: Duration,
) -> Result<(), String> {
    let ev = expect(events, "MAC command answer", deadline, |e| {
        matches!(e, HarnessEvent::MacAnswer { .. })
    })
    .await?;
    let HarnessEvent::MacAnswer { f_opts } = ev else { unreachable!() };
    if f_opts != answer {
        return Err(format!("MAC answer {f_opts:02X?}, expected {answer:02X?}"));
    }
    Ok(())
}

/// Wait until uplinks have been heard on every one of `channels`.
pub async fn uplinks_cover(
    events: &mut Events,
    channels: &[u32],
    deadline: Duration,
) -> Result<(), String> {
    let mut missing: BTreeSet<u32> = channels.iter().copied().collect();
    let all_heard = expect(events, "uplinks on every channel", deadline, |e| {
        if let HarnessEvent::HeartbeatDecrypted { freq_hz, .. } = e {
            missing.remove(freq_hz);
        }
        missing.is_empty()
    })
    .await;
    all_heard.map(|_| ()).map_err(|e| format!("{e} (never heard: {missing:?})"))
}

/// Require the next `count` uplinks to all be on `freq_hz` at `datarate`.
pub async fn uplinks_confined(
    events: &mut Events,
    freq_hz: u32,
    datarate: DataRate,
    count: usize,
    deadline: Duration,
) -> Result<(), String> {
    for _ in 0..count {
        let ev = expect(events, "uplink on the assigned channel", deadline, |e| {
            matches!(e, HarnessEvent::HeartbeatDecrypted { .. })
        })
        .await?;
        let HarnessEvent::HeartbeatDecrypted { freq_hz: f, datarate: d, fcnt, .. } = ev else {
            unreachable!()
        };
        if (f, d) != (freq_hz, datarate) {
            return Err(format!(
                "uplink FCnt {fcnt} on {f} Hz {d:?}, expected {freq_hz} Hz {datarate:?}"
            ));
        }
    }
    Ok(())
}
