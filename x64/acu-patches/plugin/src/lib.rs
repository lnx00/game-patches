mod plugin;

use acu_patches_core::{config::CONFIG, patches};
use anyhow::Result;
use framework::PatchManager;
use framework::{ResultLogExt, utils::platform};
use plugin::{ACUPluginInfo, ACUPluginLoaderInterface, PLUGIN_API_VERSION, make_version};
use std::sync::RwLock;
use windows::Win32::Foundation::HINSTANCE;

const MY_PLUGIN_VERSION: u64 = make_version(0, 5, 2, 0);

static PATCH_MANAGER: RwLock<Option<PatchManager>> = RwLock::new(None);

fn run() -> Result<()> {
    let mut patch_manager = PatchManager::new();

    log::info!("Initializing patches...");
    patches::register_all(&mut patch_manager);

    log::info!("Applying patches...");
    patch_manager.apply_all(&CONFIG);

    // Keep PatchManager alive so Drop-managed hooks stay installed for the lifetime of the plugin.
    *PATCH_MANAGER.write().unwrap() = Some(patch_manager);

    log::info!("Patches ready!");

    Ok(())
}

extern "C" fn init_patches(_plugin_loader: &ACUPluginLoaderInterface) -> bool {
    // Unhook NtProtectVirtualMemory
    log::info!("Unhooking NtProtectVirtualMemory...");
    platform::unhook_prot_memory().warn_and_continue("failed to unhook NtProtectVirtualMemory");

    if let Err(e) = run() {
        log::error!("Fatal error: {:#}", e);
    }

    true
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn ACUPluginStart(
    plugin_loader: &ACUPluginLoaderInterface,
    your_plugin_info_out: &mut ACUPluginInfo,
) -> bool {
    let _ = plugin_loader.init_logger();

    log::info!(
        "Hello ACUFixes plugin loader version {}",
        plugin_loader.m_plugin_loader_version
    );

    your_plugin_info_out.m_plugin_api_version = PLUGIN_API_VERSION;
    your_plugin_info_out.m_plugin_version = MY_PLUGIN_VERSION;

    your_plugin_info_out.m_init_stage_when_code_patches_are_safe_to_apply = Some(init_patches);

    true
}

#[unsafe(no_mangle)]
#[allow(non_snake_case)]
extern "system" fn DllMain(_dll_module: HINSTANCE, _call_reason: u32, _: *mut ()) -> bool {
    true
}
