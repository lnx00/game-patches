use framework::{LazyModule, LazySignature};

/* Modules */

// 0x50EE0000
pub static GAME_MODULE: LazyModule = LazyModule::new("FC3_d3d11.dll");

/* Signatures */

// FC3_d3d11.dll+1A04C17: jbe short loc_528E4C3E
pub static CLAMP_INPUT_CONDITION: LazySignature =
    LazySignature::new(&GAME_MODULE, "76 ? 0F 2F C3 72");

// FC3_d3d11.dll+2BAA77: fmul ds:CONST_FLT_2_4
pub static CALC_SENSITIVITY: LazySignature =
    LazySignature::new(&GAME_MODULE, "D8 0D ? ? ? ? D8 05 ? ? ? ? D9 1C 24");

// FC3_d3d11.dll+2BAD0D: fsub ds:CONST_FLT_0_4
pub static LOAD_SENSITIVITY_SLIDER: LazySignature =
    LazySignature::new(&GAME_MODULE, "D8 25 ? ? ? ? D8 0D ? ? ? ? D8 0D ? ? ? ? E8");
