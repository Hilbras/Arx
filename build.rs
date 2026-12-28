//! Build script: assemble the Multiboot entry stub (`kernel/boot.s`) into an
//! object file and hand it to the linker alongside the Rust code.
//!
//! We assemble with the host `cc` (gcc is present on this machine) targeting
//! 32-bit protected mode, which matches how Multiboot drops us into the kernel.

use std::env;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());

    // Assemble each hand-written stub into its own object, linked into the
    // kernel image alongside the Rust objects.
    // AP trampoline: assemble, then link as a flat binary at physical 0x8000
    // so its internal absolute references are exactly right; embed the binary
    // into the kernel via incbin (Rust side) and copy to 0x8000 at boot.
    let apobj = out_dir.join("ap_trampoline.o");
    let apbin = out_dir.join("ap_trampoline.bin");
    let status = Command::new("cc")
        .args(["-c", "-m32", "-ffreestanding", "-nostdlib"])
        .arg("kernel/ap_trampoline.s")
        .arg("-o")
        .arg(&apobj)
        .status()
        .expect("cc for ap_trampoline failed");
    assert!(status.success(), "assembling ap_trampoline.s failed");
    let apld = out_dir.join("ap_trampoline.lds");
    std::fs::write(
        &apld,
        "OUTPUT_FORMAT(elf32-i386)\nOUTPUT_ARCH(i386)\nENTRY(ap_trampoline_start)\nSECTIONS { . = 0x8000; .ap_trampoline : { KEEP(*(.ap_trampoline)) } /DISCARD/ : { *(*) } }\n",
    )
    .unwrap();
    let ldstatus = Command::new("ld")
        .args(["-m", "elf_i386", "-T"])
        .arg(&apld)
        .arg("-e")
        .arg("ap_trampoline_start")
        .arg("-o")
        .arg(&apbin)
        .arg("--oformat=binary")
        .arg(&apobj)
        .status()
        .expect("ld for ap_trampoline failed");
    assert!(ldstatus.success(), "linking ap_trampoline.bin failed");
    println!("cargo:rerun-if-changed=kernel/ap_trampoline.s");

    // Embed the blob: generate a tiny asm file with the absolute blob path,
    // assemble with cc into ap_blob.o, link it in.
    let incbin_src = out_dir.join("ap_blob.s");
    std::fs::write(
        &incbin_src,
        format!(
            ".section .rodata\n.global ap_trampoline_bin\n.global ap_trampoline_bin_end\nap_trampoline_bin:\n.incbin \"{}\"\nap_trampoline_bin_end:\n",
            apbin.display()
        ),
    )
    .unwrap();
    let apblob_obj = out_dir.join("ap_blob.o");
    let status = Command::new("cc")
        .args(["-c", "-m64", "-ffreestanding", "-nostdlib"])
        .arg(&incbin_src)
        .arg("-o")
        .arg(&apblob_obj)
        .status()
        .expect("cc for ap_blob failed");
    assert!(status.success(), "assembling ap_blob.s failed");
    println!("cargo:rustc-link-arg={}", apblob_obj.display());

    for src in ["boot.s", "task_switch.s"] {
        let obj = out_dir.join(src.replace(".s", ".o"));

        // -m64: assemble for x86_64 long mode, matching the Rust target.
        // -ffreestanding -nostdlib: no libc assumptions.
        let status = Command::new("cc")
            .args(["-c", "-m64", "-ffreestanding", "-nostdlib"])
            .arg(format!("kernel/{src}"))
            .arg("-o")
            .arg(&obj)
            .status()
            .expect("failed to invoke cc — is gcc installed?");
        assert!(status.success(), "assembling {src} failed");

        println!("cargo:rustc-link-arg={}", obj.display());
        println!("cargo:rerun-if-changed=kernel/{src}");
    }
    println!("cargo:rerun-if-changed=kernel/linker.ld");
}
