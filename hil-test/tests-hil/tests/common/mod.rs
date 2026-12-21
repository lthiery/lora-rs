//! Shared machinery for the paired-scenario suites: the network-side fixture
//! wrapper (`Net`) and the scenario drivers. Each bench DUT gets its own thin
//! suite binary (scenarios.rs = NUCLEO-WL55JC, scenarios_l072.rs =
//! B-L072Z-LRWAN1, scenarios_e5.rs = Wio-E5 mini) registering the same
//! drivers against its firmware crate.

use banc_host::{DeviceSuite, DeviceTest, Failed, Rig, TestCx};
use lora_hil_device_steps::{HEARTBEAT, HEARTBEAT_FPORT};
use lora_hil_harness::Harness;
use lora_hil_harness::checks::{self, Events};
use lora_hil_harness::network::{HarnessEvent, JoinPolicy, NetworkConfig, RxWindow};
use lora_hil_harness::region::Region;
use lora_hil_harness::scenarios::{ChannelPlan, dl_settings};
use std::net::SocketAddr;
use std::time::Duration;

/// Firmware crate to build/flash; the env var overrides for CI, where the
/// device tests come from the workflow's checkout rather than the bench one.
/// `target` names the rig's `[[target]]` entry for the board this crate
/// runs on: its chip, probe and probe-rs server reach the crate's cargo
/// runner as BANC_TARGET_* environment, so nothing rig-specific lives here.
/// --offline is the bench default (the lounas sandbox hangs cargo's network
/// probe); HIL_FW_OFFLINE=0 drops it for the CI runner, which has no
/// registry cache on purpose and fetches from crates.io.
pub fn device_suite(env_var: &str, default_crate_dir: String, target: &str) -> DeviceSuite {
    let fw_crate = std::env::var(env_var).unwrap_or(default_crate_dir);
    let mut suite = DeviceSuite::new(fw_crate, "join").target(target);
    suite.cargo_args.push("--release".into());
    if std::env::var("HIL_FW_OFFLINE").map(|v| v != "0").unwrap_or(true) {
        suite.cargo_args.push("--offline".into());
    }
    suite
}

/// Where the bench gateway's packet forwarder sends its uplinks: the address
/// of the rig's `gateway` instrument, or :1730 on every interface. Rigs that
/// share a host need distinct ports.
fn gateway_addr(rig: &Rig) -> Result<SocketAddr, Failed> {
    match rig.config.instrument("gateway").and_then(|gw| gw.address.as_deref()) {
        Some(addr) => {
            addr.parse().map_err(|e| Failed::from(format!("rig gateway address '{addr}': {e}")))
        }
        None => Ok(SocketAddr::from(([0, 0, 0, 0], 1730))),
    }
}

/// The network-side fixture for one scenario: the Semtech-UDP harness running
/// as a task, its events teed into banc evidence on the way to the test.
/// Dropping it aborts the harness task, releasing its port for the next
/// scenario (they share one process under the banc runner).
pub struct Net {
    pub events: Events,
    harness_task: tokio::task::JoinHandle<()>,
    /// On remote rigs (a "relay" assistant in the rig config), the pump
    /// carrying gateway datagrams between the rig daemon and our local
    /// harness socket. Dropped with the scenario, like the harness.
    _relay: Option<lora_hil_harness::relay::RelayPump>,
}

impl Drop for Net {
    fn drop(&mut self) {
        self.harness_task.abort();
    }
}

impl Net {
    pub async fn bind(cx: &TestCx, config: NetworkConfig) -> Result<Net, Failed> {
        let addr = gateway_addr(&cx.rig)?;
        // The previous scenario's harness task releases the socket at its
        // first poll after abort; absorb that race with a short retry.
        let mut attempt = 0;
        let (mut harness, raw_events) = loop {
            // The bind error is not Send; stringify it before awaiting.
            let err = match Harness::bind(addr, config.clone()).await {
                Ok(pair) => break pair,
                Err(e) => e.to_string(),
            };
            if attempt >= 10 {
                return Err(Failed::from(format!(
                    "cannot bind {addr} (another harness still running?): {err}"
                )));
            }
            attempt += 1;
            tokio::time::sleep(Duration::from_millis(200)).await;
        };
        let harness_task = tokio::spawn(async move { harness.run().await });

        // Remote rig: gateway datagrams arrive via the rig daemon rather
        // than directly on our port. The pump is per-scenario like the harness;
        // the daemon replays its peer table to each fresh connection.
        let relay = match cx.rig.config.assistant("relay") {
            Some(_) => {
                let node = cx
                    .rig
                    .assistant("relay")
                    .await
                    .map_err(|e| Failed::from(format!("connecting to rig daemon: {e}")))?;
                let harness_addr = SocketAddr::from(([127, 0, 0, 1], addr.port()));
                Some(
                    lora_hil_harness::relay::RelayPump::start(node, harness_addr)
                        .await
                        .map_err(|e| Failed::from(format!("starting relay pump: {e}")))?,
                )
            }
            None => None,
        };

        // Tee every fixture event into evidence so a failing scenario dumps
        // the full network-side narrative.
        let (tx, events) = tokio::sync::mpsc::unbounded_channel();
        let evidence = cx.evidence.clone();
        let mut raw_events = raw_events;
        tokio::spawn(async move {
            while let Some(ev) = raw_events.recv().await {
                evidence.record("net", format!("{ev:?}"));
                let _ = tx.send(ev);
            }
        });

        let mut net = Net { events, harness_task, _relay: relay };

        // Downlink-readiness gate: after a rebind the gateway can deliver
        // uplinks (PUSH_DATA) before it has registered its downlink socket
        // (PULL_DATA keepalive, ~10 s period). A JoinAccept dispatched in
        // that window dies with AckRecv and burns a device join attempt —
        // seen live 2026-08-03 (paired_join_dlsettings_rx2: JoinAcceptSent
        // at 6.8 s failed, GatewayConnected only at 7.5 s). Wait for the
        // registration before letting the scenario proceed.
        net.expect("gateway PULL_DATA registration", Duration::from_secs(30), |e| {
            matches!(e, HarnessEvent::GatewayConnected { .. })
        })
        .await?;

        Ok(net)
    }

    /// Wait for an event matching `pred`, failing the scenario on deadline.
    /// Non-matching events are skipped (busy RF neighborhood); all of them
    /// are already in evidence via the tee.
    pub async fn expect(
        &mut self,
        what: &str,
        deadline: Duration,
        pred: impl FnMut(&HarnessEvent) -> bool,
    ) -> Result<HarnessEvent, Failed> {
        checks::expect(&mut self.events, what, deadline, pred).await.map_err(Failed::from)
    }

    /// The device flashes, boots, sends a JoinRequest and is sent an accept.
    /// Generous first deadline: the ELF transfer and flash alone take ~20 s.
    async fn expect_join_answered(&mut self) -> Result<(), Failed> {
        self.expect("JoinRequest", Duration::from_secs(120), |e| {
            matches!(e, HarnessEvent::JoinRequestReceived { .. })
        })
        .await?;
        self.expect("JoinAccept dispatch", Duration::from_secs(10), |e| {
            matches!(e, HarnessEvent::JoinAcceptSent { .. })
        })
        .await?;
        self.expect_tx_ack().await
    }

    async fn expect_tx_ack(&mut self) -> Result<(), Failed> {
        self.expect("gateway TX_ACK", Duration::from_secs(10), |e| {
            matches!(e, HarnessEvent::DownlinkAcked | HarnessEvent::DownlinkFailed { .. })
        })
        .await?;
        Ok(())
    }
}

/// How long a device may take to get a joined session's uplink through,
/// join retries and their backoff included.
const JOINED_UPLINK: Duration = Duration::from_secs(180);

pub async fn join_ok(cx: &TestCx, device: &mut DeviceTest, region: Region) -> Result<(), Failed> {
    let mut net = Net::bind(cx, NetworkConfig::new(region)).await?;
    device.start();
    net.expect_join_answered().await?;

    let hb = net
        .expect("decrypted heartbeat", JOINED_UPLINK, |e| {
            matches!(e, HarnessEvent::HeartbeatDecrypted { .. })
        })
        .await?;
    let HarnessEvent::HeartbeatDecrypted { fcnt, fport, payload, .. } = hb else { unreachable!() };
    if fcnt != 0 {
        return Err(format!("expected first frame of a fresh session, got FCnt {fcnt}").into());
    }
    if fport != HEARTBEAT_FPORT {
        return Err(format!("expected heartbeat on fport {HEARTBEAT_FPORT}, got {fport}").into());
    }
    if payload != HEARTBEAT {
        return Err(format!("unexpected heartbeat payload: {payload:02X?}").into());
    }
    // Device-side verdict (semihosting exit via probe-rs) is awaited by the
    // suite after this body returns.
    Ok(())
}

/// Negative-scenario driver: the device must never join and, critically, no
/// heartbeat may decrypt. With TamperMic the fixture still stores the honest
/// session keys, so a wrongly-accepted join betrays itself by producing
/// decryptable heartbeats; their absence is the network-side verdict.
pub async fn join_never(
    cx: &TestCx,
    device: &mut DeviceTest,
    region: Region,
    policy: JoinPolicy,
) -> Result<(), Failed> {
    let expect_accepts = matches!(policy, JoinPolicy::TamperMic);
    let config = NetworkConfig { policy, ..NetworkConfig::new(region) };
    let mut net = Net::bind(cx, config).await?;
    device.start();

    if expect_accepts {
        // The tampered accept must actually go out over the air for the
        // device-side rejection to mean anything.
        net.expect_join_answered().await?;
    } else {
        net.expect("JoinRequest", Duration::from_secs(120), |e| {
            matches!(e, HarnessEvent::JoinRequestReceived { .. })
        })
        .await?;
    }

    // The device exhausts its attempts and reports its own verdict; wait for
    // it here so everything the fixture will ever see is queued before the
    // drain below.
    device.verdict().await?;

    // A decrypted heartbeat anywhere means the DUT accepted a join it must
    // not have.
    while let Ok(ev) = net.events.try_recv() {
        if matches!(ev, HarnessEvent::HeartbeatDecrypted { .. }) {
            return Err(
                format!("heartbeat decrypted during a negative join scenario: {ev:?}").into()
            );
        }
        if !expect_accepts && matches!(ev, HarnessEvent::JoinAcceptSent { .. }) {
            return Err("harness sent a JoinAccept under JoinPolicy::Ignore".into());
        }
    }
    Ok(())
}

/// DLSettings driver: the JoinAccept carries nonstandard RX parameters and
/// the harness answers heartbeats with a downlink timed/datarated per those
/// parameters. The device-side verdict is receiving that downlink; a device
/// that did not adopt them listens in the wrong window.
pub async fn join_dlsettings(
    cx: &TestCx,
    device: &mut DeviceTest,
    region: Region,
    window: RxWindow,
) -> Result<(), Failed> {
    let mut net = Net::bind(cx, dl_settings(region, window)).await?;
    device.start();
    net.expect_join_answered().await?;

    net.expect("data downlink scheduled", JOINED_UPLINK, |e| {
        matches!(e, HarnessEvent::DataDownlinkScheduled { .. })
    })
    .await?;
    net.expect_tx_ack().await
}

/// EU868 channel plan driver: the network changes the device's channels and
/// watches where its uplinks go.
#[allow(dead_code, reason = "each suite binary compiles this module; only EU868 ones use it")]
pub async fn channel_plan(
    cx: &TestCx,
    device: &mut DeviceTest,
    plan: ChannelPlan,
) -> Result<(), Failed> {
    let mut net = Net::bind(cx, plan.network()).await?;
    device.start();
    net.expect_join_answered().await?;
    plan.verdict(&mut net.events, JOINED_UPLINK).await.map_err(Failed::from)
}
