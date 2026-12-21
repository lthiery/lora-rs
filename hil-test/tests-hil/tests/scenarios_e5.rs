//! Two-sided HIL scenarios for the Wio-E5 mini DUT (STM32WLE5JC) on the
//! EU868 rig: the join scenarios of scenarios.rs plus the ways a network
//! changes a dynamic channel plan. The device side is ../tests-hil-fw built
//! for this board and region; the rig target is named "e5".

mod common;

use banc_host::DeviceSuite;
use common::{channel_plan, join_dlsettings, join_never, join_ok};
use lora_hil_harness::network::{JoinPolicy, RxWindow};
use lora_hil_harness::region::Region;
use lora_hil_harness::scenarios::ChannelPlan;

const REGION: Region = Region::Eu868;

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
    scenario paired_cflist, device_test: "tests::uplink_walk", |cx, device| {
        channel_plan(&cx, &mut device, ChannelPlan::CfList).await?;
    }
    scenario paired_new_channel, device_test: "tests::uplink_walk", |cx, device| {
        channel_plan(&cx, &mut device, ChannelPlan::NewChannel).await?;
    }
    scenario paired_dl_channel, device_test: "tests::dl_channel", |cx, device| {
        channel_plan(&cx, &mut device, ChannelPlan::DlChannel).await?;
    }
    scenario paired_link_adr, device_test: "tests::uplink_walk_adr", |cx, device| {
        channel_plan(&cx, &mut device, ChannelPlan::LinkAdr).await?;
    }
}

fn device_suite() -> DeviceSuite {
    let mut suite = common::device_suite(
        "HIL_FW_CRATE_E5",
        concat!(env!("CARGO_MANIFEST_DIR"), "/../tests-hil-fw").into(),
        "e5",
    );
    suite
        .cargo_args
        .extend(["--no-default-features", "--features", "wio-e5-mini,eu868"].map(Into::into));
    suite
}
