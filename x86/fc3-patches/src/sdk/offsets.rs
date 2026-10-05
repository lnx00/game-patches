use framework::{LazyModule, LazySignature};

/* Modules */

// 0x50EE0000
pub static GAME_MODULE: LazyModule = LazyModule::new("FC3_d3d11.dll");

/* Signatures */

// FC3_d3d11.dll+1A04C17: jbe short loc_528E4C3E
pub static CLAMP_INPUT_CONDITION: LazySignature =
    LazySignature::new(&GAME_MODULE, "76 ? 0F 2F C3 72");

// FC3_d3d11.dll+1062FEB: fmul ds:CONST_FLT_2_4
pub static CALC_SENSITIVITY: LazySignature = LazySignature::new(
    &GAME_MODULE,
    "D8 0D ? ? ? ? D8 05 ? ? ? ? D9 5F ? E8 ? ? ? ? E8",
);

// FC3_d3d11.dll+141C5E3: fsub ds:CONST_FLT_0_4
pub static LOAD_SENSITIVITY_SLIDER: LazySignature =
    LazySignature::new(&GAME_MODULE, "D8 25 ? ? ? ? 0D ? ? ? ? 89 45");
