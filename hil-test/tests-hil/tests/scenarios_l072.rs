//! Two-sided HIL scenarios for the B-L072Z-LRWAN1 DUT (SX1276 via the Murata
//! CMWX1ZZABZ module): the same five scenarios as scenarios.rs, driving the
//! on-target embedded-tests in ../tests-hil-fw-l072. See scenarios.rs for the
//! suite mechanics; the two differ only in which firmware crate they flash
//! and which rig target ("l072") it goes to.
//!
//! This DUT joins as DevEUI 00..02 (same AppKey), so bench captures can tell
//! the boards apart. Scenarios from both suites serialize on the banc rig
//! lock; only one DUT is ever active, the other sits halted on its probe.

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
        "HIL_FW_CRATE_L072",
        concat!(env!("CARGO_MANIFEST_DIR"), "/../tests-hil-fw-l072").into(),
        "l072",
    )
}
