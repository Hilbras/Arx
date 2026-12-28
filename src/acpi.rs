//! ACPI table discovery: RSDP → RSDT/XSDT → MADT.
//!
//! The PVH boot info hands us the RSDP physical address directly (no signature
//! scan needed). From there we walk the table structure to find the MADT
//! (APIC), whose entries list every CPU's LAPIC — the input for M4 AP bring-up.
//!
//! All table addresses are physical; everything we need lives in the low
//! 1 MiB (RSDP) and below 4 GiB (tables), readable via the boot identity map
//! until M4 switches to proper high-half mapping.

use crate::boot::BootInfo;

/// Root System Description Pointer (ACPI 2.0+ style, 8-byte length).
#[repr(C, packed)]
pub struct Rsdp {
    pub signature: [u8; 8], // "RSD PTR "
    pub checksum: u8,
    pub oem_id: [u8; 6],
    pub revision: u8,
    pub rsdt_addr: u32,
    // ACPI 2.0+:
    pub length: u32,
    pub xsdt_addr: u64,
    pub extended_checksum: u8,
    pub reserved: [u8; 3],
}

/// SDT header common to RSDT/XSDT/MADT entries.
#[repr(C, packed)]
pub struct SdtHeader {
    pub signature: [u8; 4],
    pub length: u32,
    pub revision: u8,
    pub checksum: u8,
    pub oem_id: [u8; 6],
    pub oem_table_id: [u8; 8],
    pub oem_revision: u32,
    pub creator_id: u32,
    pub creator_revision: u32,
}

/// Unaligned-safe SDT header read (ACPI tables may sit at 4-byte alignment).
unsafe fn read_sdt_header(paddr: u64) -> SdtHeader {
    let b = |o: u64| core::ptr::read_volatile((paddr + o) as *const u8);
    let u32le = |o: u64| {
        core::ptr::read_volatile((paddr + o) as *const u8) as u32
            | (core::ptr::read_volatile((paddr + o + 1) as *const u8) as u32) << 8
            | (core::ptr::read_volatile((paddr + o + 2) as *const u8) as u32) << 16
            | (core::ptr::read_volatile((paddr + o + 3) as *const u8) as u32) << 24
    };
    SdtHeader {
        signature: [b(0), b(1), b(2), b(3)],
        length: u32le(4),
        revision: b(8),
        checksum: b(9),
        oem_id: [b(10), b(11), b(12), b(13), b(14), b(15)],
        oem_table_id: [0; 8],
        oem_revision: 0,
        creator_id: 0,
        creator_revision: 0,
    }
}

impl SdtHeader {
    fn sig(&self) -> [u8; 4] {
        self.signature
    }
}

/// MADT (APIC) table entry types we care about.
pub const MADT_LAPIC: u8 = 0; // processor local APIC
pub const MADT_IOAPIC: u8 = 1;
pub const MADT_INT_OVERRIDE: u8 = 2;
pub const MADT_LAPIC_NMI: u8 = 4;

/// Processor Local APIC structure (type 0), 8 bytes total.
#[repr(C, packed)]
#[derive(Clone, Copy)]
pub struct MadtLapic {
    pub typ: u8,
    pub length: u8,
    pub acpi_uid: u8,
    pub apic_id: u8,
    pub flags: u32,
}

pub const LAPIC_ENABLED: u32 = 1;
pub const LAPIC_ONLINE_CAPABLE: u32 = 1 << 1; // ACPI 6.0+

#[derive(Clone, Copy)]
pub struct CpuEntry {
    pub apic_id: u8,
    pub acpi_uid: u8,
    pub enabled: bool,
}

pub struct MadtInfo {
    pub cpus: [CpuEntry; 32],
    pub nr_cpus: usize,
    pub lapic_base: u64, // local APIC MMIO base from MADT (usually 0xFEE00000)
    pub ioapic_base: Option<u64>,
}

const MAX_ACPI_TABLE: u64 = 1 << 20;

/// ACPI checksum: sum of all bytes is 0 mod 256.
unsafe fn checksum_ok(paddr: u64, len: u64) -> bool {
    if len == 0 || len > MAX_ACPI_TABLE {
        return false;
    }
    let mut sum: u8 = 0;
    for i in 0..len {
        sum = sum.wrapping_add(core::ptr::read_volatile((paddr + i) as *const u8));
    }
    sum == 0
}

/// Validate RSDP signature and checksum (extended checksum for ACPI 2.0+).
unsafe fn rsdp_valid(paddr: u64) -> bool {
    let sig = core::ptr::read_volatile(paddr as *const [u8; 8]);
    if &sig != b"RSD PTR " {
        return false;
    }
    let rev = core::ptr::read_volatile((paddr + 15) as *const u8);
    if rev >= 2 {
        let len = core::ptr::read_volatile((paddr + 20) as *const u32) as u64;
        if !(36..=4096).contains(&len) {
            return false;
        }
        return checksum_ok(paddr, len);
    }
    checksum_ok(paddr, 20)
}

/// Read an SDT header and validate its checksum and length.
unsafe fn valid_sdt(paddr: u64) -> Option<SdtHeader> {
    let hdr = read_sdt_header(paddr);
    if hdr.length < 36 || hdr.length as u64 > MAX_ACPI_TABLE {
        return None;
    }
    if !checksum_ok(paddr, hdr.length as u64) {
        return None;
    }
    Some(hdr)
}

/// Walk RSDP → RSDT/XSDT → MADT. Returns None if signatures or checksums fail.
pub unsafe fn find_madt(rsdp_paddr: u64) -> Option<MadtInfo> {
    if !rsdp_valid(rsdp_paddr) {
        return None;
    }

    // Prefer XSDT (ACPI 2.0+, 64-bit addrs); fall back to RSDT.
    let mut madt_paddr: Option<u64> = None;
    let revision = core::ptr::read_volatile((rsdp_paddr + 15) as *const u8);
    if revision >= 2 {
        let xsdt_paddr = core::ptr::read_volatile((rsdp_paddr + 24) as *const u64);
        if xsdt_paddr != 0 {
            if let Some(hdr) = valid_sdt(xsdt_paddr) {
                let entries = ((hdr.length as usize) - 36) / 8;
                let base = xsdt_paddr + 36;
                for i in 0..entries {
                    let entry = (base + (i * 8) as u64) as *const u64;
                    let tbl = core::ptr::read_volatile(entry) as u64;
                    if tbl == 0 {
                        continue;
                    }
                    let th = read_sdt_header(tbl);
                    if th.sig() == *b"APIC" && valid_sdt(tbl).is_some() {
                        madt_paddr = Some(tbl);
                        break;
                    }
                }
            }
        }
    }

    if madt_paddr.is_none() {
        let rsdt = core::ptr::read_volatile((rsdp_paddr + 16) as *const u32) as u32 as u64;
        if rsdt != 0 {
            if let Some(hdr) = valid_sdt(rsdt) {
                let entries = ((hdr.length as usize) - 36) / 4;
                let base = rsdt + 36;
                for i in 0..entries {
                    // Byte-wise u32 read: RSDT entries need not be 4-aligned.
                    let ea = base + (i * 4) as u64;
                    let tbl = (core::ptr::read_volatile(ea as *const u8) as u64)
                        | (core::ptr::read_volatile((ea + 1) as *const u8) as u64) << 8
                        | (core::ptr::read_volatile((ea + 2) as *const u8) as u64) << 16
                        | (core::ptr::read_volatile((ea + 3) as *const u8) as u64) << 24;
                    if tbl == 0 {
                        continue;
                    }
                    let th = read_sdt_header(tbl);
                    if th.sig() == *b"APIC" && valid_sdt(tbl).is_some() {
                        madt_paddr = Some(tbl);
                        break;
                    }
                }
            }
        }
    }

    let madt = madt_paddr?;
    parse_madt(madt)
}

/// Parse the MADT's variable-length entries.
unsafe fn parse_madt(madt_paddr: u64) -> Option<MadtInfo> {
    let hdr = valid_sdt(madt_paddr)?;
    if hdr.sig() != *b"APIC" || hdr.length < 44 {
        return None;
    }
    // MADT body: local APIC address (u32, physical base of LAPIC MMIO),
    // flags (u32), then entries.
    // Byte-wise u32: MADT may sit at any 4-byte alignment; stay safe regardless.
    let lapic_base = (core::ptr::read_volatile((madt_paddr + 36) as *const u8) as u64)
        | (core::ptr::read_volatile((madt_paddr + 37) as *const u8) as u64) << 8
        | (core::ptr::read_volatile((madt_paddr + 38) as *const u8) as u64) << 16
        | (core::ptr::read_volatile((madt_paddr + 39) as *const u8) as u64) << 24;

    let mut info = MadtInfo {
        cpus: [CpuEntry { apic_id: 0, acpi_uid: 0, enabled: false }; 32],
        nr_cpus: 0,
        lapic_base,
        ioapic_base: None,
    };

    let mut off = madt_paddr + 44u64; // 36 header + 4 lapic_base + 4 flags
    let end = madt_paddr + hdr.length as u64;
    while off + 2 <= end {
        let typ = core::ptr::read_volatile(off as *const u8);
        let len = core::ptr::read_volatile((off + 1) as *const u8);
        if len < 2 || off + len as u64 > end {
            break;
        }
        if typ == MADT_LAPIC && len >= 8 {
            let u8at = |o: u64| core::ptr::read_volatile(o as *const u8);
            let u32at = |o: u64| {
                (core::ptr::read_volatile(o as *const u8) as u32)
                    | (core::ptr::read_volatile((o + 1) as *const u8) as u32) << 8
                    | (core::ptr::read_volatile((o + 2) as *const u8) as u32) << 16
                    | (core::ptr::read_volatile((o + 3) as *const u8) as u32) << 24
            };
            let acpi_uid = u8at(off + 2);
            let apic_id = u8at(off + 3);
            let flags = u32at(off + 4);
            let enabled = flags & (LAPIC_ENABLED | LAPIC_ONLINE_CAPABLE) != 0;
            if info.nr_cpus < 32 {
                info.cpus[info.nr_cpus] = CpuEntry {
                    apic_id,
                    acpi_uid,
                    enabled,
                };
                info.nr_cpus += 1;
            }
        } else if typ == MADT_IOAPIC && len >= 12 {
            let ioapic_addr = (core::ptr::read_volatile((off + 4) as *const u8) as u64)
                | (core::ptr::read_volatile((off + 5) as *const u8) as u64) << 8
                | (core::ptr::read_volatile((off + 6) as *const u8) as u64) << 16
                | (core::ptr::read_volatile((off + 7) as *const u8) as u64) << 24;
            info.ioapic_base = Some(ioapic_addr);
        }
        off += len as u64;
    }
    Some(info)
}

/// Convenience: read the RSDP address the PVH loader gave us.
pub fn rsdp_from_boot(bi: &BootInfo) -> Option<u64> {
    bi.rsdp_addr
}
