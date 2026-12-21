//! On-target HIL tests for the STM32WL DUTs, one board and one region per
//! build (cargo features). Each test runs the shared ../../device-steps
//! against the tests-hil fixture.
#![no_std]
#![no_main]

use defmt_rtt as _;

#[embedded_test::tests]
mod tests {
    use embassy_stm32::gpio::{Level, Output, Speed};
    use embassy_stm32::rng::{self, Rng};
    use embassy_stm32::spi::{mode::Master, Spi};
    use embassy_stm32::time::Hertz;
    use embassy_stm32::{bind_interrupts, dma, peripherals};
    use embassy_time::Delay;
    use lora_hil_device_steps as steps;
    use lora_hil_fw_tests::iv::{InterruptHandler, Stm32wlInterfaceVariant, SubghzSpiDevice};
    use lora_phy::lorawan_radio::LorawanRadio;
    use lora_phy::sx126x::{self, Stm32wl, Sx126x, TcxoCtrlVoltage};
    use lora_phy::LoRa;
    use lorawan_device::async_device::{Device, EmbassyTimer};
    #[cfg(feature = "eu868")]
    use lorawan_device::region::{self, Region, DR};
    #[cfg(feature = "us915")]
    use lorawan_device::region::{Subband, US915};

    const MAX_TX_POWER: u8 = 14;
    const DEVEUI: [u8; 8] = [0, 0, 0, 0, 0, 0, 0, 1];

    bind_interrupts!(struct Irqs{
        SUBGHZ_RADIO => InterruptHandler;
        RNG => rng::InterruptHandler<peripherals::RNG>;
        DMA1_CHANNEL1 => dma::InterruptHandler<peripherals::DMA1_CH1>;
        DMA1_CHANNEL2 => dma::InterruptHandler<peripherals::DMA1_CH2>;
    });

    type HilDevice = Device<
        LorawanRadio<
            Sx126x<
                SubghzSpiDevice<Spi<'static, embassy_stm32::mode::Async, Master>>,
                Stm32wlInterfaceVariant<Output<'static>>,
                Stm32wl,
            >,
            Delay,
            MAX_TX_POWER,
        >,
        EmbassyTimer,
        Rng<'static, peripherals::RNG>,
    >;

    #[init]
    async fn init() -> HilDevice {
        let mut config = embassy_stm32::Config::default();
        {
            use embassy_stm32::rcc::*;
            config.rcc.hse = Some(Hse {
                freq: Hertz(32_000_000),
                mode: HseMode::Bypass,
                prescaler: HsePrescaler::DIV1,
            });
            config.rcc.sys = Sysclk::PLL1_R;
            config.rcc.pll = Some(Pll {
                source: PllSource::HSE,
                prediv: PllPreDiv::DIV2,
                mul: PllMul::MUL6,
                divp: None,
                divq: Some(PllQDiv::DIV2),
                divr: Some(PllRDiv::DIV2),
            });
        }
        let p = embassy_stm32::init(config);

        // RF switch controls: RX, TX (high-power PA), enable.
        #[cfg(feature = "nucleo-wl55jc")]
        let (rf_rx, rf_tx, rf_en) = (
            Output::new(p.PC4, Level::Low, Speed::High),
            Output::new(p.PC5, Level::Low, Speed::High),
            Some(Output::new(p.PC3, Level::High, Speed::High)),
        );
        #[cfg(feature = "wio-e5-mini")]
        let (rf_rx, rf_tx, rf_en) = (
            Output::new(p.PA4, Level::Low, Speed::High),
            Output::new(p.PA5, Level::Low, Speed::High),
            None,
        );

        let spi = Spi::new_subghz(p.SUBGHZSPI, p.DMA1_CH1, p.DMA1_CH2, Irqs);
        let spi = SubghzSpiDevice(spi);
        let use_high_power_pa = true;
        let config = sx126x::Config {
            chip: Stm32wl { use_high_power_pa },
            tcxo_ctrl: Some(TcxoCtrlVoltage::Ctrl1V7),
            use_dcdc: true,
            rx_boost: false,
        };
        let iv =
            Stm32wlInterfaceVariant::new(Irqs, use_high_power_pa, Some(rf_rx), Some(rf_tx), rf_en)
                .unwrap();
        let lora = LoRa::new(Sx126x::new(spi, iv, config), true, Delay).await.unwrap();

        let radio: LorawanRadio<_, _, MAX_TX_POWER> = lora.into();
        #[cfg(feature = "us915")]
        let region = {
            let mut us915 = US915::new();
            us915.set_join_bias(Subband::_2);
            us915.into()
        };
        #[cfg(feature = "eu868")]
        let region = region::Configuration::new(Region::EU868);
        Device::new(region, radio, EmbassyTimer::new(), Rng::new(p.RNG, Irqs))
    }

    /// Plumbing smoke test: no radio use; proves embedded-test + probe-rs +
    /// semihosting work on this chip before anything RF-dependent runs.
    #[test]
    #[timeout(30)]
    async fn smoke(_device: HilDevice) {
        assert_eq!(2 + 2, 4);
    }

    // The device-side steps and their verdicts live in ../../device-steps;
    // the timeouts leave room for every join retry and its backoff.

    #[test]
    #[timeout(240)]
    async fn join_ok(mut device: HilDevice) {
        steps::join(&mut device, &mut Delay, &steps::join_mode(DEVEUI)).await.unwrap();
        // One post-join uplink so the harness can verify session keys.
        steps::heartbeat(&mut device, &mut Delay).await.unwrap();
    }

    #[test]
    #[timeout(150)]
    async fn join_never_accepted(mut device: HilDevice) {
        let mode = steps::join_mode(DEVEUI);
        steps::join_never_accepted(&mut device, &mut Delay, &mode).await.unwrap();
    }

    #[test]
    #[timeout(300)]
    async fn join_dlsettings(mut device: HilDevice) {
        steps::join(&mut device, &mut Delay, &steps::join_mode(DEVEUI)).await.unwrap();
        // An RX1DROffset only shows above DR0.
        #[cfg(feature = "eu868")]
        steps::pin_datarate(&mut device, DR::_5).unwrap();
        steps::expect_magic_downlink(&mut device, &mut Delay).await.unwrap();
    }

    /// Network verdict: the channels these uplinks are heard on.
    #[cfg(feature = "eu868")]
    #[test]
    #[timeout(300)]
    async fn uplink_walk(mut device: HilDevice) {
        steps::join(&mut device, &mut Delay, &steps::join_mode(DEVEUI)).await.unwrap();
        steps::pin_datarate(&mut device, DR::_5).unwrap();
        steps::uplink_walk(&mut device, &mut Delay).await.unwrap();
    }

    /// The same with the network in charge of the data rate.
    #[cfg(feature = "eu868")]
    #[test]
    #[timeout(300)]
    async fn uplink_walk_adr(mut device: HilDevice) {
        steps::join(&mut device, &mut Delay, &steps::join_mode(DEVEUI)).await.unwrap();
        steps::uplink_walk(&mut device, &mut Delay).await.unwrap();
    }

    /// The network moves RX1 of one channel, then sends its downlink there.
    #[cfg(feature = "eu868")]
    #[test]
    #[timeout(300)]
    async fn dl_channel(mut device: HilDevice) {
        steps::join(&mut device, &mut Delay, &steps::join_mode(DEVEUI)).await.unwrap();
        steps::pin_datarate(&mut device, DR::_5).unwrap();
        steps::expect_magic_downlink(&mut device, &mut Delay).await.unwrap();
    }
}
