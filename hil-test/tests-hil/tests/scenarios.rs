//! Two-sided HIL scenarios for the NUCLEO-WL55JC DUT: each test pairs the
//! network-side fixture with an on-target embedded-test in ../tests-hil-fw,
//! flashed through that crate's cargo runner on the rig target named "wl55".
//!
//! Runs on the banc harness (github.com/lthiery/banc) via `paired_suite!`:
//! each scenario is declared next to the name of its device-side twin, gets a
//! `DeviceTest` handle it starts once its fixture is up, and cannot pass
//! without the device-side verdict (the suite awaits it after every body).
//! On a machine without the rig (no banc-rig.toml/BANC_RIG) every scenario reports
//! ignored instead of failing; on the rig, access is serialized by a
//! cross-process file lock and all fixture events are attached as evidence
//! when a scenario fails.
//!
//! Requirements on the rig: gateway pkt_fwd up, DUT connected, the
//! gateway port free (no other harness bound to it).

mod common;

use banc_host::DeviceSuite;
use common::{join_dlsettings, join_never, join_ok};
use lora_hil_harness::network::{JoinPolicy, RxWindow};
use lora_hil_harness::region::Region;

const REGION: Region = Region::Us915;

banc_host::paired_suite! {
    device_suite: device_suite(),
    scenario paired_join_ok, device_test: "tests::join_ok", |cx, device| {
        join_ok(&cx, &mut device, REGION).await?;
    }
    scenario paired_join_tamper_mic, device_test: "tests::join_never_accepted", |cx, device| {
        join_never(&cx, &mut device, REGION, JoinPolicy::TamperMic).await?;
    }
    scenario paired_join_ignored, device_test: "tests::join_never_accepted", |cx, device| {
        join_never(&cx, &mut device, REGION, JoinPolicy::Ignore).await?;
    }
    scenario paired_join_dlsettings_rx1, device_test: "tests::join_dlsettings", |cx, device| {
        join_dlsettings(&cx, &mut device, REGION, RxWindow::Rx1).await?;
    }
    scenario paired_join_dlsettings_rx2, device_test: "tests::join_dlsettings", |cx, device| {
        join_dlsettings(&cx, &mut device, REGION, RxWindow::Rx2).await?;
    }
}

fn device_suite() -> DeviceSuite {
    common::device_suite(
        "HIL_FW_CRATE",
        concat!(env!("CARGO_MANIFEST_DIR"), "/../tests-hil-fw").into(),
        "wl55",
    )
}
