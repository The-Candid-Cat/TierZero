mod app;
mod theme;

use app::{try_wake_existing_instance, TierZeroApp};
use egui::{IconData, Vec2, ViewportBuilder, WindowLevel};
use tierzero_core::{AppConfig, MachineProfile};

fn main() -> eframe::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--toggle" || a == "--wake") {
        if try_wake_existing_instance() {
            return Ok(());
        }
    }
    if args.iter().any(|a| a == "--cli-check") {
        let profile = MachineProfile::collect();
        let pulse = tierzero_core::tools::sample_health_pulse();
        let xray = tierzero_core::run_machine_xray();
        println!("=== TierZero Machine Profile ===");
        println!("{}", profile.to_prompt_context());
        println!("=== Live Health Pulse ===");
        println!(
            "Status: {} ({}) | CPU: {:.1}% | RAM: {:.1}/{:.1} GB ({:.0}%) | Disk: {:.1} GB free ({:.0}% used) | GPU: {}",
            pulse.status,
            pulse.summary,
            pulse.cpu_pct,
            pulse.ram_used_gb,
            pulse.ram_total_gb,
            pulse.ram_pct,
            pulse.disk_free_gb,
            pulse.disk_used_pct,
            pulse.gpu_summary
        );
        println!("=== Instant Machine X-Ray ({}ms) ===", xray.scan_ms);
        for f in &xray.findings {
            println!("  - [{}] {} — {}", f.level, f.headline, f.detail);
        }
        return Ok(());
    }

    let cfg = AppConfig::load();
    let window_level = if cfg.always_on_top {
        WindowLevel::AlwaysOnTop
    } else {
        WindowLevel::Normal
    };

    let options = eframe::NativeOptions {
        viewport: ViewportBuilder::default()
            .with_title("TierZero — Desktop IT Helper")
            .with_inner_size(Vec2::new(480.0, 700.0))
            .with_min_inner_size(Vec2::new(230.0, 48.0))
            .with_window_level(window_level)
            .with_icon(build_app_icon()),
        ..Default::default()
    };

    eframe::run_native(
        "TierZero",
        options,
        Box::new(|cc| Ok(Box::new(TierZeroApp::new(cc)))),
    )
}

/// Generates a crisp 32x32 indigo-emerald rounded badge icon at startup (no external PNG asset needed).
fn build_app_icon() -> IconData {
    let size = 32usize;
    let mut rgba = vec![0u8; size * size * 4];
    for y in 0..size {
        for x in 0..size {
            let idx = (y * size + x) * 4;
            let fx = x as f32 - 15.5;
            let fy = y as f32 - 15.5;
            let dist = (fx * fx + fy * fy).sqrt();
            if dist <= 14.5 {
                // Inner emerald status dot at top-right
                let dx = x as f32 - 22.0;
                let dy = y as f32 - 10.0;
                let dot_dist = (dx * dx + dy * dy).sqrt();
                if dot_dist <= 3.6 {
                    rgba[idx] = 52;
                    rgba[idx + 1] = 211;
                    rgba[idx + 2] = 153;
                    rgba[idx + 3] = 255;
                } else {
                    // Indigo gradient disc
                    rgba[idx] = (88 + (x * 2).min(45)) as u8;
                    rgba[idx + 1] = (104 + (y * 2).min(45)) as u8;
                    rgba[idx + 2] = 245;
                    rgba[idx + 3] = 255;
                }
            }
        }
    }
    IconData {
        rgba,
        width: size as u32,
        height: size as u32,
    }
}
