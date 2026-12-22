use std::sync::OnceLock;

use egui_wgpu::{WgpuSetup, WgpuSetupCreateNew, WgpuSetupExisting};

pub fn shared_gpu_setup(configure: impl FnOnce(&mut WgpuSetupCreateNew)) -> WgpuSetup {
    static SHARED: OnceLock<WgpuSetupExisting> = OnceLock::new();
    SHARED
        .get_or_init(|| {
            let mut setup = egui_kittest::wgpu::default_wgpu_setup();
            if let WgpuSetup::CreateNew(new) = &mut setup {
                new.instance_descriptor.flags = egui_wgpu::wgpu::InstanceFlags::empty();
                new.instance_descriptor.backends.remove(egui_wgpu::wgpu::Backends::GL);
                configure(new);
            }
            let state = egui_kittest::wgpu::create_render_state(setup, egui_wgpu::RendererOptions::PREDICTABLE);
            WgpuSetupExisting {
                instance: state.instance.clone(),
                adapter: state.adapter.clone(),
                device: state.device.clone(),
                queue: state.queue.clone(),
            }
        })
        .clone()
        .into()
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                rust_files(&path, out);
            } else if path.extension().is_some_and(|e| e == "rs") {
                out.push(path);
            }
        }
    }

    #[test]
    fn the_shared_setup_offers_no_gl_adapter() {
        let egui_wgpu::WgpuSetup::Existing(shared) = super::shared_gpu_setup(|_| {}) else {
            panic!("not shared");
        };
        let all = pollster::block_on(shared.instance.enumerate_adapters(egui_wgpu::wgpu::Backends::all()));
        let gl = all.iter().filter(|a| a.get_info().backend == egui_wgpu::wgpu::Backend::Gl).count();
        assert_eq!(gl, 0, "dropping GL adapters from parallel tests panics with EGL BadAccess");
    }

    #[test]
    fn no_test_makes_its_own_gpu_instance() {
        let crates = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let allowed = ["agent-ui/src/testing.rs", "app/src/stall_check.rs"];
        let banned = ["default_wgpu_setup", "create_render_state", "WgpuTestRenderer", ".wgpu()"];
        let mut files = Vec::new();
        rust_files(crates, &mut files);
        let mut bad = Vec::new();
        for file in files {
            let name = file.strip_prefix(crates).unwrap().to_string_lossy().replace('\\', "/");
            if allowed.contains(&name.as_str()) {
                continue;
            }
            let text = std::fs::read_to_string(&file).unwrap();
            let renders = text.contains("Harness::") && text.contains(".render()");
            if banned.iter().any(|b| text.contains(b)) || (renders && !text.contains("gpu_setup")) {
                bad.push(name);
            }
        }
        assert!(bad.is_empty(), "use agent_ui::testing::shared_gpu_setup, parallel instances segfault: {bad:?}");
    }
}
