use std::ptr::addr_of;

use crate::sdk::offsets;
use anyhow::Result;
use framework::{BytePatch, Patch};

/*
    Even the lowest in-game sensitivity option is too high for
    modern mice with high DPI. We can fix this issue by modifying
    the calculation of slider values into engine values and using
    custom scale/offsets to lower the sensitivity range.

    We also need to adjust the inverse calculation used for loading
    the current slider value, so it displays correctly.
*/

static MIN_SENSITIVITY: f32 = 0.01;
static MAX_SENSITIVITY: f32 = 0.8;
static SENSITIVITY_SCALE: f32 = MAX_SENSITIVITY - MIN_SENSITIVITY;
static INV_SENSITIVITY_SCALE: f32 = 1.0 / SENSITIVITY_SCALE;

pub struct SensitivityFix {
    patch_calc: BytePatch<12>,
    patch_slider_base: BytePatch<6>,
    patch_slider_scale: BytePatch<6>,
}

impl Patch for SensitivityFix {
    fn name() -> &'static str
    where
        Self: Sized,
    {
        "Sensitivity Fix"
    }

    fn config_key(&self) -> Option<&'static str> {
        Some("sensitivity_fix")
    }

    fn init() -> Result<Box<dyn Patch>>
    where
        Self: Sized,
    {
        let target_addr_calc = offsets::CALC_SENSITIVITY.get()?;
        let target_addr_slider_base = offsets::LOAD_SENSITIVITY_SLIDER.get()?;
        let target_addr_slider_scale = offsets::LOAD_SENSITIVITY_SLIDER.get()? + 0xE;

        let [a0, a1, a2, a3] = (addr_of!(SENSITIVITY_SCALE) as usize as u32).to_le_bytes();
        let [b0, b1, b2, b3] = (addr_of!(MIN_SENSITIVITY) as usize as u32).to_le_bytes();
        let [c0, c1, c2, c3] = (addr_of!(INV_SENSITIVITY_SCALE) as usize as u32).to_le_bytes();

        let bytes_calc: [u8; 12] = [
            0xD8, 0x0D, a0, a1, a2, a3, // fmul ds:SENSITIVITY_SCALE
            0xD8, 0x05, b0, b1, b2, b3, // fadd ds:MIN_SENSITIVITY
        ];

        let bytes_slider_base: [u8; 6] = [
            0xD8, 0x25, b0, b1, b2, b3, // fsub ds:MIN_SENSITIVITY
        ];

        let bytes_slider_scale: [u8; 6] = [
            0xD8, 0x0D, c0, c1, c2, c3, // fmul ds:INV_SENSITIVITY_SCALE
        ];

        Ok(Box::new(Self {
            patch_calc: BytePatch::new(target_addr_calc, bytes_calc),
            patch_slider_base: BytePatch::new(target_addr_slider_base, bytes_slider_base),
            patch_slider_scale: BytePatch::new(target_addr_slider_scale, bytes_slider_scale),
        }))
    }

    fn apply(&mut self) -> Result<()> {
        self.patch_calc.apply()?;
        self.patch_slider_base.apply()?;
        self.patch_slider_scale.apply()?;
        Ok(())
    }

    fn revert(&mut self) -> Result<()> {
        self.patch_slider_scale.revert()?;
        self.patch_slider_base.revert()?;
        self.patch_calc.revert()?;
        Ok(())
    }
}
