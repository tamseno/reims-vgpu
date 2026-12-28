//! Period of a fixed Mac framebuffer while it extrapolates sparse interrupts.
//!
//! This is only the timing the x86 guest derives for a listed mode. A monitor's
//! measured period is a different clock. Replacing this period between sparse
//! requests can move the next calibration by a fraction of a millisecond. The
//! hardware clock still drives callers asking for a stream of interrupts.

use super::DisplayState;

/// The integer period in nanoseconds of guest/kext/src/RgfxModeTiming.hpp.
/// Use the actual scanout dimensions. The same rate at another resolution can
/// have a different integer period because pixel clocks step by 10 kHz.
fn timing_ns(width: u32, height: u32, mhz: u32) -> Option<u64> {
    if width == 0 || height == 0 || mhz == 0 {
        return None;
    }
    let h = u128::from(height);
    let m = u128::from(mhz);
    let blank = m * 460;
    if blank >= 1_000_000_000 {
        return None;
    }
    let lines = (h * blank).div_ceil(1_000_000_000 - blank).max(8 + 6 + 1);
    let pixels = (u128::from(width) + 80) * (h + lines);
    let raw = pixels * m / 1_000;
    let clock = ((raw + raw / 1_000_000) / 10_000 + 1) * 10_000;
    u64::try_from(pixels * 1_000_000_000 / clock).ok()
}

/// Use only a rate and size the guest was offered together. A custom timing's
/// pixel clock cannot be recovered from a refresh rate alone.
pub(super) fn period(state: &DisplayState) -> Option<u64> {
    if state.asleep || state.arm.next == 0 || state.arm.deliveries >= 2 {
        return None;
    }
    let scan = state.scanout?;
    let rate = state.rate_mhz?;
    let offered = state
        .told
        .as_ref()?
        .iter()
        .any(|m| (m.width, m.height, m.refresh_mhz) == (scan.width, scan.height, rate));
    if !offered {
        return None;
    }
    timing_ns(scan.width, scan.height, rate)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::display::{Mode, Scanout};

    #[test]
    fn standard_timings_match_the_framebuffer_pixel_clock_ratio() {
        for (width, height, rate, expected) in [
            (3840, 2160, 160_000, 6_249_958),
            (3840, 2160, 144_000, 6_944_427),
            (1920, 1080, 160_000, 6_249_832),
            (3840, 2160, 119_880, 8_341_589),
            (5120, 2880, 59_940, 16_683_166),
            (640, 480, 50_000, 19_988_782),
        ] {
            assert_eq!(timing_ns(width, height, rate), Some(expected));
        }
        assert_eq!(timing_ns(0, 480, 60_000), None);
        assert_eq!(timing_ns(640, 0, 60_000), None);
        assert_eq!(timing_ns(640, 480, 0), None);
        assert_eq!(timing_ns(640, 480, u32::MAX), None);
    }

    #[test]
    fn a_reset_a_long_subscription_and_a_custom_mode_do_not_extrapolate() {
        let m = Mode {
            width: 3840,
            height: 2160,
            refresh_mhz: 160_000,
            scale_120ths: 240,
        };
        let mut state = DisplayState {
            scanout: Some(Scanout {
                width: m.width,
                height: m.height,
                stride: m.width * 4,
                offset: 0,
            }),
            rate_mhz: Some(m.refresh_mhz),
            told: Some(vec![m]),
            ..DisplayState::default()
        };
        assert_eq!(period(&state), None);
        state.arm.test_time = Some(5_000_000_000);
        state.arm.enable();
        assert_eq!(period(&state), None);
        state.arm.test_time = Some(10_000_000_000);
        state.arm.enable();
        assert_eq!(period(&state), Some(6_249_958));
        state.arm.published(5_000_000_000);
        assert_eq!(state.arm.deliveries, 0);
        state.arm.published(10_000_000_000);
        assert_eq!(period(&state), Some(6_249_958));
        state.arm.published(10_000_000_000);
        assert_eq!(period(&state), None);
        state.arm.test_time = Some(15_000_000_000);
        state.arm.enable();
        state.asleep = true;
        assert_eq!(period(&state), None);
        state.asleep = false;
        assert_eq!(period(&state), Some(6_249_958));
        state.told = Some(vec![
            Mode {
                width: 1920,
                height: 1080,
                ..m
            },
            Mode {
                refresh_mhz: 144_000,
                ..m
            },
        ]);
        assert_eq!(period(&state), None);
        state.told = Some(vec![m]);
        state.arm.test_time = Some(15_007_000_000);
        state.arm.enable();
        assert_eq!(period(&state), None);
    }
}
