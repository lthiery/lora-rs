//! The paired scenarios without a rig: the lorawan-device stack runs the same
//! device steps as the DUTs, over a simulated radio that delivers a downlink
//! only if the open receive window matches it in time, frequency and
//! modulation. Time is virtual, so real backoffs and windows cost nothing.

use lora_hil_device_steps::{self as steps, Failure};
use lora_hil_harness::checks::Events;
use lora_hil_harness::network::{
    Downlink, HarnessEvent, JoinPolicy, Network, NetworkConfig, RxWindow, Uplink,
};
use lora_hil_harness::region::Region;
use lora_hil_harness::scenarios::{ChannelPlan, dl_settings};
use lorawan_device::async_device::radio::{
    PhyRxTx, RfConfig, RxConfig, RxQuality, RxStatus, Timer, TxConfig,
};
use lorawan_device::async_device::{Device, SendResponse, Timings};
use lorawan_device::region::{self, DR, Subband, US915};
use semtech_udp::DataRate;
use std::time::Duration;
use tokio::time::Instant;

const DEVEUI: [u8; 8] = [0, 0, 0, 0, 0, 0, 0, 1];
/// Far beyond any scenario: a check that needs it has failed.
const DEADLINE: Duration = Duration::from_secs(600);
/// How early the device opens a receive window.
const WINDOW_LEAD_MS: u32 = 20;

struct SimRadio {
    network: Network,
    clock: Instant,
    on_air: Option<Downlink>,
    window: Option<RxConfig>,
}

impl SimRadio {
    fn now_us(&self) -> u32 {
        self.clock.elapsed().as_micros() as u32
    }
}

/// The modulation as numbers: the registry and in-tree `lora-modulation`
/// crates have distinct types.
fn matches_modulation(rf: &RfConfig, datarate: DataRate) -> bool {
    let bb = rf.modulation.lora().expect("LoRa only");
    (bb.sf.factor(), bb.bw.hz())
        == (datarate.spreading_factor().factor(), datarate.bandwidth().hz())
}

fn airtime(rf: &RfConfig, len: usize) -> Duration {
    let bb = rf.modulation.lora().expect("LoRa only");
    Duration::from_micros(bb.time_on_air_us(Some(8), true, len as u8).into())
}

fn to_datarate(rf: &RfConfig) -> DataRate {
    let bb = rf.modulation.lora().expect("LoRa only");
    let bw = match bb.bw.hz() {
        125_000 => "BW125",
        250_000 => "BW250",
        500_000 => "BW500",
        other => panic!("{other} Hz uplink"),
    };
    format!("SF{}{bw}", bb.sf.factor()).parse().expect("a Semtech datarate")
}

impl Timings for SimRadio {
    fn get_rx_window_lead_time_ms(&self) -> u32 {
        WINDOW_LEAD_MS
    }
}

impl PhyRxTx for SimRadio {
    type PhyError = &'static str;
    const MAX_RADIO_POWER: u8 = 14;

    async fn tx(&mut self, config: TxConfig, buf: &[u8]) -> Result<(), Self::PhyError> {
        tokio::time::sleep(airtime(&config.rf, buf.len())).await;
        self.on_air = self.network.handle_uplink(&Uplink {
            data: buf.to_vec(),
            freq_hz: config.rf.frequency,
            datarate: to_datarate(&config.rf),
            rssi: -60,
            tmst: self.now_us(),
        });
        Ok(())
    }

    async fn setup_rx(&mut self, config: RxConfig) -> Result<(), Self::PhyError> {
        self.window = Some(config);
        Ok(())
    }

    async fn rx_continuous(&mut self, _: &mut [u8]) -> Result<(usize, RxQuality), &'static str> {
        Err("class A only")
    }

    async fn rx_single(&mut self, buf: &mut [u8]) -> Result<RxStatus, Self::PhyError> {
        let rf = self.window.take().ok_or("rx without setup")?.rf;
        let lead_us = WINDOW_LEAD_MS * 1_000;
        let opened = self.now_us();
        let Some(downlink) = self.on_air.take_if(|d| {
            // The preamble starts while the window is waiting for one.
            d.tmst.checked_sub(opened).is_some_and(|early| early <= 2 * lead_us)
                && d.freq_hz == rf.frequency
                && matches_modulation(&rf, d.datarate)
        }) else {
            tokio::time::sleep(Duration::from_micros((2 * lead_us).into())).await;
            return Ok(RxStatus::RxTimeout);
        };
        tokio::time::sleep(airtime(&rf, downlink.data.len())).await;
        buf[..downlink.data.len()].copy_from_slice(&downlink.data);
        Ok(RxStatus::Rx(downlink.data.len(), RxQuality::new(-60, 10)))
    }
}

struct SimTimer {
    created: Instant,
    reset: Instant,
}

impl Timer for SimTimer {
    fn reset(&mut self) {
        self.reset = Instant::now();
    }
    async fn at(&self, millis: u64) {
        tokio::time::sleep_until(self.reset + Duration::from_millis(millis)).await;
    }
    async fn delay_ms(&self, millis: u64) {
        tokio::time::sleep(Duration::from_millis(millis)).await;
    }
    async fn now_ms(&self) -> Option<u64> {
        Some(self.created.elapsed().as_millis() as u64)
    }
}

struct Delay;

impl embedded_hal_async::delay::DelayNs for Delay {
    async fn delay_ns(&mut self, ns: u32) {
        tokio::time::sleep(Duration::from_nanos(ns.into())).await;
    }
}

/// xorshift64, seeded per run so channel choices vary but reproduce.
struct Rng(u64);

impl rand_core::RngCore for Rng {
    fn next_u32(&mut self) -> u32 {
        self.next_u64() as u32
    }
    fn next_u64(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn fill_bytes(&mut self, dest: &mut [u8]) {
        for byte in dest {
            *byte = self.next_u32() as u8;
        }
    }
    fn try_fill_bytes(&mut self, dest: &mut [u8]) -> Result<(), rand_core::Error> {
        self.fill_bytes(dest);
        Ok(())
    }
}

type SimDevice = Device<SimRadio, SimTimer, Rng>;

const SEEDS: std::ops::RangeInclusive<u64> = 1..=20;

fn device(config: NetworkConfig, seed: u64) -> (SimDevice, Events) {
    let region = match config.region {
        Region::Us915 => {
            let mut us915 = US915::new();
            us915.set_join_bias(Subband::_2);
            us915.into()
        }
        Region::Eu868 => region::Configuration::new(region::Region::EU868),
    };
    let (network, events) = Network::new(config);
    let now = Instant::now();
    let radio = SimRadio { network, clock: now, on_air: None, window: None };
    let timer = SimTimer { created: now, reset: now };
    let rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
    (Device::new(region, radio, timer, rng), events)
}

fn heartbeats(events: &mut Events) -> usize {
    std::iter::from_fn(|| events.try_recv().ok())
        .filter(|e| matches!(e, HarnessEvent::HeartbeatDecrypted { .. }))
        .count()
}

/// The data rate the DLSettings scenarios need: on EU868 an RX1DROffset
/// only shows above DR0.
fn dl_settings_datarate(region: Region) -> Option<DR> {
    match region {
        Region::Us915 => None,
        Region::Eu868 => Some(DR::_5),
    }
}

#[tokio::test(start_paused = true)]
async fn join_ok() {
    for region in [Region::Us915, Region::Eu868] {
        for seed in SEEDS {
            let (mut device, mut events) = device(NetworkConfig::new(region), seed);
            steps::join(&mut device, &mut Delay, &steps::join_mode(DEVEUI)).await.unwrap();
            let sent = steps::heartbeat(&mut device, &mut Delay).await.unwrap();
            assert!(matches!(sent, SendResponse::RxComplete), "{sent:?}");
            assert_eq!(heartbeats(&mut events), 1);
        }
    }
}

#[tokio::test(start_paused = true)]
async fn bad_or_missing_accepts_never_join() {
    for region in [Region::Us915, Region::Eu868] {
        for policy in [JoinPolicy::Ignore, JoinPolicy::TamperMic] {
            let config = NetworkConfig { policy, ..NetworkConfig::new(region) };
            let (mut device, mut events) = device(config, 1);
            let mode = steps::join_mode(DEVEUI);
            steps::join_never_accepted(&mut device, &mut Delay, &mode).await.unwrap();
            let requests = std::iter::from_fn(|| events.try_recv().ok())
                .filter(|e| matches!(e, HarnessEvent::JoinRequestReceived { .. }))
                .count();
            assert_eq!(requests, 3, "every attempt reaches the air");
        }
    }
}

#[tokio::test(start_paused = true)]
async fn dl_settings_are_adopted() {
    for region in [Region::Us915, Region::Eu868] {
        for window in [RxWindow::Rx1, RxWindow::Rx2] {
            let (mut device, _events) = device(dl_settings(region, window), 1);
            steps::join(&mut device, &mut Delay, &steps::join_mode(DEVEUI)).await.unwrap();
            if let Some(dr) = dl_settings_datarate(region) {
                steps::pin_datarate(&mut device, dr).unwrap();
            }
            steps::expect_magic_downlink(&mut device, &mut Delay).await.unwrap();
        }
    }
}

/// A network that announces default receive parameters but answers by the
/// nonstandard ones stands in for a device that ignored them.
#[tokio::test(start_paused = true)]
async fn dl_settings_scenarios_fail_a_device_that_ignores_them() {
    for region in [Region::Us915, Region::Eu868] {
        for window in [RxWindow::Rx1, RxWindow::Rx2] {
            let mut config = dl_settings(region, window);
            let answers = config.clone();
            config.join_params = NetworkConfig::new(region).join_params;
            let (mut device, _events) = device(config, 1);
            steps::join(&mut device, &mut Delay, &steps::join_mode(DEVEUI)).await.unwrap();
            if let Some(dr) = dl_settings_datarate(region) {
                steps::pin_datarate(&mut device, dr).unwrap();
            }
            device.get_mut_radio().network.set_join_params(answers.join_params);
            assert_eq!(
                steps::expect_magic_downlink(&mut device, &mut Delay).await,
                Err(Failure::NoDownlink),
                "{region:?} {window:?}"
            );
        }
    }
}

async fn run_channel_plan(
    plan: ChannelPlan,
    config: NetworkConfig,
    seed: u64,
) -> Result<(), String> {
    let (mut device, mut events) = device(config, seed);
    steps::join(&mut device, &mut Delay, &steps::join_mode(DEVEUI)).await.unwrap();
    let outcome = match plan {
        ChannelPlan::LinkAdr => steps::uplink_walk(&mut device, &mut Delay).await,
        ChannelPlan::CfList | ChannelPlan::NewChannel => {
            steps::pin_datarate(&mut device, DR::_5).unwrap();
            steps::uplink_walk(&mut device, &mut Delay).await
        }
        ChannelPlan::DlChannel => {
            steps::pin_datarate(&mut device, DR::_5).unwrap();
            steps::expect_magic_downlink(&mut device, &mut Delay).await
        }
    };
    outcome.map_err(|e| format!("device: {e:?}"))?;
    plan.verdict(&mut events, DEADLINE).await
}

const PLANS: [ChannelPlan; 4] =
    [ChannelPlan::CfList, ChannelPlan::NewChannel, ChannelPlan::DlChannel, ChannelPlan::LinkAdr];

#[tokio::test(start_paused = true)]
async fn channel_plan_changes_are_adopted() {
    for plan in PLANS {
        for seed in SEEDS {
            run_channel_plan(plan, plan.network(), seed)
                .await
                .unwrap_or_else(|e| panic!("{plan:?} seed {seed}: {e}"));
        }
    }
}

/// Without the CFList or MAC command, no channel plan verdict may pass.
#[tokio::test(start_paused = true)]
async fn channel_plan_scenarios_fail_an_unchanged_device() {
    for plan in PLANS {
        for seed in SEEDS {
            let unchanged = NetworkConfig::new(Region::Eu868);
            let result = run_channel_plan(plan, unchanged, seed).await;
            assert!(result.is_err(), "{plan:?} seed {seed} passed");
        }
    }
}
