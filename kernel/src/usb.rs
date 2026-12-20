//! Stage 19: xHCI USB host controller with HID keyboard and tablet.
//!
//! Polled (no interrupts), like the other drivers. Structures live in
//! physical frames addressed through the physmap; the controller gets
//! their physical addresses. Supports up to MAX_SLOTS devices, one
//! interrupt-IN endpoint each (the boot-protocol HID interface).
//!
//! Flow: reset controller -> event ring -> for each connected port:
//! reset -> Enable Slot -> Address Device (ep0) -> GET_DESCRIPTOR ->
//! SET_CONFIGURATION -> SET_PROTOCOL(boot) -> Configure Endpoint
//! (interrupt IN) -> post transfers -> poll events and decode HID.

use crate::serial_println;
use alloc::vec::Vec;
use core::ptr::{read_volatile, write_volatile};

const MAX_SLOTS: usize = 8;
const CMD_TRBS: usize = 256;
const EVT_TRBS: usize = 256;

// TRB types
const TRB_NORMAL: u32 = 1;
const TRB_SETUP: u32 = 2;
const TRB_DATA: u32 = 3;
const TRB_STATUS: u32 = 4;
const TRB_LINK: u32 = 6;
const TRB_ENABLE_SLOT: u32 = 9;
const TRB_ADDRESS_DEVICE: u32 = 11;
const TRB_CONFIGURE_EP: u32 = 12;
const TRB_TRANSFER_EVT: u32 = 32;
const TRB_CMD_COMPLETE: u32 = 33;
const TRB_PORT_STATUS_CHANGE: u32 = 34;

// PORTSC bits
const PORT_CCS: u32 = 1 << 0;
const PORT_PED: u32 = 1 << 1;
const PORT_PR: u32 = 1 << 4;
const PORT_PP: u32 = 1 << 9;
const PORT_SPEED_SHIFT: u32 = 10;
const PORT_CSC: u32 = 1 << 17;
const PORT_PEC: u32 = 1 << 18;
const PORT_WRC: u32 = 1 << 19;
const PORT_OCC: u32 = 1 << 20;
const PORT_PRC: u32 = 1 << 21;
const PORT_PLC: u32 = 1 << 22;
const PORT_CEC: u32 = 1 << 23;

fn phys_ptr<T>(phys: u64) -> *mut T {
    crate::memory::phys_ptr::<T>(phys)
}

fn r32(mmio: u64, off: u64) -> u32 {
    unsafe { read_volatile((mmio + off) as *const u32) }
}
fn w32(mmio: u64, off: u64, v: u32) {
    unsafe { write_volatile((mmio + off) as *mut u32, v) }
}
fn r64(mmio: u64, off: u64) -> u64 {
    unsafe { read_volatile((mmio + off) as *const u64) }
}
fn w64(mmio: u64, off: u64, v: u64) {
    unsafe { write_volatile((mmio + off) as *mut u64, v) }
}

fn tsc() -> u64 {
    unsafe { core::arch::x86_64::_rdtsc() }
}

struct Controller {
    mmio: u64,
    caplen: u64,
    max_slots: usize,
    max_ports: usize,
    db_off: u64,
    rt_off: u64,
    // command ring
    cmd_phys: u64,
    cmd_enq: usize,
    cmd_cycle: bool,
    // event ring
    evt_phys: u64,
    evt_deq: usize,
    evt_cycle: bool,
    erst_phys: u64,
    // device context base array
    dcbaa_phys: u64,
    // per-slot state
    slots: [Option<Slot>; MAX_SLOTS],
}

#[derive(Clone, Copy)]
struct Slot {
    id: u8,
    port: u8,
    speed: u8,
    ep0_ring_phys: u64,
    ep0_enq: usize,
    ep0_cycle: bool,
    int_ring_phys: u64,
    int_enq: usize,
    int_cycle: bool,
    int_dci: u8,
    kind: DeviceKind,
    hid_report: [u8; 8],
    hid_len: usize,
}

#[derive(Clone, Copy, PartialEq)]
enum DeviceKind {
    None,
    Keyboard,
    Tablet,
}

static mut CTRL: Option<Controller> = None;

fn op(ctrl: &Controller, off: u64) -> u32 {
    r32(ctrl.mmio, ctrl.caplen + off)
}
fn op_w(ctrl: &Controller, off: u64, v: u32) {
    w32(ctrl.mmio, ctrl.caplen + off, v)
}
fn rt(ctrl: &Controller, off: u64) -> u32 {
    r32(ctrl.mmio, ctrl.rt_off + off)
}
fn rt_w(ctrl: &Controller, off: u64, v: u32) {
    w32(ctrl.mmio, ctrl.rt_off + off, v)
}
// Port registers are 1-based: PORTSC of port N is at op + 0x400 + (N-1)*0x10.
fn portsc(ctrl: &Controller, port: usize) -> u32 {
    r32(ctrl.mmio, ctrl.caplen + 0x400 + ((port - 1) as u64) * 0x10)
}
fn portsc_w(ctrl: &Controller, port: usize, v: u32) {
    w32(ctrl.mmio, ctrl.caplen + 0x400 + ((port - 1) as u64) * 0x10, v)
}

fn write_trb(base: u64, idx: usize, param: u64, status: u32, control: u32) {
    let p = phys_ptr::<u8>(base) as u64;
    unsafe {
        write_volatile((p + (idx as u64) * 16) as *mut u64, param);
        write_volatile((p + (idx as u64) * 16 + 8) as *mut u32, status);
        write_volatile((p + (idx as u64) * 16 + 12) as *mut u32, control);
    }
}

fn read_trb(base: u64, idx: usize) -> (u64, u32, u32) {
    let p = phys_ptr::<u8>(base) as u64;
    unsafe {
        (
            read_volatile((p + (idx as u64) * 16) as *const u64),
            read_volatile((p + (idx as u64) * 16 + 8) as *const u32),
            read_volatile((p + (idx as u64) * 16 + 12) as *const u32),
        )
    }
}

fn alloc_zeroed_frame() -> Option<u64> {
    let f = crate::memory::alloc_frame()?;
    let phys = x86_64::PhysAddr::from(f.start_address()).as_u64();
    unsafe {
        core::ptr::write_bytes(phys_ptr::<u8>(phys), 0, 4096);
    }
    Some(phys)
}

impl Controller {
    // ---- rings -----------------------------------------------------

    fn cmd_submit(&mut self, slot: u8, param: u64, status: u32, typ: u32) -> bool {
        let idx = self.cmd_enq;
        let cycle = self.cmd_cycle as u32;
        // Slot id lives in control bits 24..32 (required by Address
        // Device / Configure Endpoint; 0 for Enable Slot).
        write_trb(self.cmd_phys, idx, param, status, (typ << 10) | ((slot as u32) << 24) | cycle);
        let mut next = idx + 1;
        if next == CMD_TRBS - 1 {
            // Link TRB back to the start, toggling the cycle bit.
            let start = self.cmd_phys;
            write_trb(
                self.cmd_phys,
                CMD_TRBS - 1,
                start,
                0,
                (TRB_LINK << 10) | ((self.cmd_cycle as u32) << 1) | 1,
            );
            next = 0;
            self.cmd_cycle = !self.cmd_cycle;
        }
        self.cmd_enq = next;
        // ring the command doorbell (doorbell 0)
        w32(self.mmio, self.db_off, 0);
        true
    }

    /// Pop one event TRB, advancing the event ring (and ERDP).
    fn event_pop(&mut self) -> Option<(u64, u32, u32)> {
        let idx = self.evt_deq;
        let (param, status, control) = read_trb(self.evt_phys, idx);
        let cycle = self.evt_cycle as u32;
        if control & 1 != cycle {
            return None; // ring empty
        }
        let mut next = idx + 1;
        if next >= EVT_TRBS {
            next = 0;
            self.evt_cycle = !self.evt_cycle;
        }
        self.evt_deq = next;
        // ERDP: clear EHB (bit 3), point at the next entry.
        let erdp = self.evt_phys + (next as u64) * 16;
        rt_w(self, 0x20 + 0x18, (erdp as u32) | (1 << 3));
        rt_w(self, 0x20 + 0x1C, (erdp >> 32) as u32);
        Some((param, status, control))
    }

    /// Wait for a command completion event (type 33) for `slot_hint`.
    fn wait_cmd_event(&mut self, timeout_tsc: u64) -> Option<(u32, u8)> {
        // returns (completion code, slot id)
        let start = tsc();
        loop {
            while let Some((_param, status, control)) = self.event_pop() {
                let typ = (control >> 10) & 0x3F;
                if typ == TRB_CMD_COMPLETE {
                    let code = (status >> 24) & 0xFF;
                    let slot = ((control >> 24) & 0xFF) as u8;
                    return Some((code, slot));
                }
                // ignore other events here
            }
            if tsc().wrapping_sub(start) > timeout_tsc {
                return None;
            }
        }
    }

    /// Submit a command and wait for its completion (code 1 = success).
    fn command(&mut self, slot: u8, param: u64, status: u32, typ: u32, timeout_tsc: u64) -> Option<u8> {
        self.cmd_submit(slot, param, status, typ);
        let (code, slot) = self.wait_cmd_event(timeout_tsc)?;
        if code != 1 {
            serial_println!("USB: command type={typ} failed, completion code={code}");
            return None;
        }
        Some(slot)
    }

    fn slot(&mut self, id: u8) -> Option<&mut Slot> {
        self.slots.iter_mut().flatten().find(|s| s.id == id)
    }

    fn db(&self, slot: u8, target: u8) {
        w32(self.mmio, self.db_off + 4 * slot as u64, target as u32);
    }

    // ---- control transfers ----------------------------------------

    /// One control transfer on ep0. Returns bytes received for IN
    /// transfers (0 for OUT) or None on failure.
    fn control(&mut self, slot_id: u8, bm: u8, req: u8, val: u16, index: u16, len: u16, buf_phys: Option<u64>) -> Option<usize> {
        let s = *self.slot(slot_id)?;
        let enq0 = s.ep0_enq;
        let cycle = s.ep0_cycle;
        let mut enq = enq0;
        let mut cyc = cycle;
        let mut push = |param: u64, status: u32, control: u32, enq: &mut usize, cyc: &mut bool| {
            let mut idx = *enq;
            let c = *cyc as u32;
            write_trb(s.ep0_ring_phys, idx, param, status, control | c);
            idx += 1;
            if idx == 255 {
                write_trb(s.ep0_ring_phys, 255, s.ep0_ring_phys, 0, (TRB_LINK << 10) | ((*cyc as u32) << 1) | 1);
                idx = 0;
                *cyc = !*cyc;
            }
            *enq = idx;
        };
        let setup = (bm as u64)
            | ((req as u64) << 8)
            | ((val as u64) << 16)
            | ((index as u64) << 32)
            | ((len as u64) << 48);
        let dir_in = bm & 0x80 != 0;
        // Setup stage: IDT=1 (bit 6) + TRT (bits 16..18): 0 no data,
        // 2 OUT, 3 IN.
        let trt: u32 = if len == 0 {
            0
        } else if dir_in {
            3
        } else {
            2
        };
        push(setup, 8, (TRB_SETUP << 10) | (trt << 16) | (1 << 6), &mut enq, &mut cyc);
        if len > 0 {
            let buf = buf_phys?;
            push(buf, len as u32, (TRB_DATA << 10) | if dir_in { 1 << 16 } else { 0 }, &mut enq, &mut cyc);
        }
        // Status stage direction is opposite to the data stage:
        // IN data -> OUT status (0), OUT data -> IN status (1),
        // no data -> IN status (1).
        let status_dir: u32 = if len > 0 && dir_in { 0 } else { 1 };
        // IOC (bit 5) is required on the Status Stage: QEMU only posts the
        // Transfer Event when it is set (confirmed with xHCI tracing
        // against SeaBIOS's working enumeration).
        push(0, 0, (TRB_STATUS << 10) | (status_dir << 16) | (1 << 5), &mut enq, &mut cyc);
        // store ring state
        if let Some(s) = self.slot(slot_id) {
            s.ep0_enq = enq;
            s.ep0_cycle = cyc;
        }
        self.db(slot_id, 1); // ep0 DCI = 1
        // wait for the transfer event on ep0 (generous: the guest can be slow)
        let start = tsc();
        let timeout = 30_000_000_000u64;
        loop {
            while let Some((_param, status, control)) = self.event_pop() {
                let typ = (control >> 10) & 0x3F;
                if typ == TRB_TRANSFER_EVT {
                    let ep = ((control >> 16) & 0x1F) as u8;
                    let code = (status >> 24) & 0xFF;
                    if ep == 1 {
                        if code != 1 && code != 13 {
                            // 13 = short packet (success)
                            serial_println!("USB: control transfer failed code={code}");
                            return None;
                        }
                        let residual = (status & 0xFFFFFF) as usize;
                        return Some(len as usize - residual);
                    }
                }
            }
            if tsc().wrapping_sub(start) > timeout {
                // Show what (if anything) is on the event ring.
                while let Some((param, status, control)) = self.event_pop() {
                    serial_println!(
                        "USB: late event type={} code={} param=0x{param:x} status=0x{status:x} ctrl=0x{control:x}",
                        (control >> 10) & 0x3F,
                        (status >> 24) & 0xFF
                    );
                }
                // Read back the device context EP0 state and dequeue
                // pointer: did the controller consume the TRBs at all?
                let dev_ctx = unsafe {
                    read_volatile((phys_ptr::<u64>(self.dcbaa_phys) as *const u64).add(slot_id as usize))
                };
                if dev_ctx != 0 {
                    let ep0 = phys_ptr::<u8>(dev_ctx) as u64 + 32;
                    unsafe {
                        let st = read_volatile(ep0 as *const u32) & 0x7;
                        let dq_lo = read_volatile((ep0 + 8) as *const u32);
                        let dq_hi = read_volatile((ep0 + 12) as *const u32);
                        serial_println!(
                            "USB: ep0 state={st} deq=0x{:x} (ring=0x{enq0:x})",
                            ((dq_hi as u64) << 32) | ((dq_lo & !0xF) as u64),
                            enq0 = s.ep0_ring_phys
                        );
                    }
                }
                serial_println!(
                    "USB: control transfer timeout (USBSTS=0x{:x})",
                    r32(self.mmio, self.caplen + 4)
                );
                for i in 0..6usize {
                    let (pa, st, ct) = read_trb(self.evt_phys, i);
                    if ct != 0 {
                        serial_println!("USB: evt[{i}] param=0x{pa:x} status=0x{st:x} ctrl=0x{ct:x}");
                    }
                }
                return None;
            }
        }
    }
}

fn read_u16(buf_phys: u64, off: u64) -> u16 {
    unsafe { read_volatile((phys_ptr::<u8>(buf_phys) as u64 + off) as *const u16) }
}
fn read_u8(buf_phys: u64, off: u64) -> u8 {
    unsafe { read_volatile((phys_ptr::<u8>(buf_phys) as u64 + off) as *const u8) }
}

/// GET_DESCRIPTOR into a frame; returns bytes read.
fn get_descriptor(ctrl: &mut Controller, slot: u8, dtype: u8, index: u8, buf_phys: u64, len: u16) -> Option<Vec<u8>> {
    let n = ctrl.control(slot, 0x80, 6, ((dtype as u16) << 8) | index as u16, 0, len, Some(buf_phys))?;
    let mut out = Vec::new();
    for i in 0..n {
        out.push(read_u8(buf_phys, i as u64));
    }
    Some(out)
}

fn port_reset(ctrl: &Controller, port: usize) -> Option<u32> {
    let v = portsc(ctrl, port);
    if v & PORT_CCS == 0 {
        return None;
    }
    // Keep the powered bit, set PR.
    portsc_w(ctrl, port, (v & PORT_PP) | PORT_PR);
    let start = tsc();
    loop {
        let v = portsc(ctrl, port);
        if v & PORT_PRC != 0 && v & PORT_PED != 0 {
            // clear change bits (RW1C): write them back
            portsc_w(ctrl, port, (v & PORT_PP) | (v & (PORT_CSC | PORT_PEC | PORT_WRC | PORT_OCC | PORT_PRC | PORT_PLC | PORT_CEC)));
            return Some(portsc(ctrl, port));
        }
        if tsc().wrapping_sub(start) > 2_000_000_000 {
            return None;
        }
    }
}

fn speed_of(psc: u32) -> u8 {
    ((psc >> PORT_SPEED_SHIFT) & 0xF) as u8
}

/// Build the input context for Address Device (slot + ep0).
fn address_device(ctrl: &mut Controller, slot: u8, speed: u8, port: usize, ep0_ring: u64, max_pkt: u16, bsr: bool) -> bool {
    let input = match alloc_zeroed_frame() {
        Some(p) => p,
        None => return false,
    };
    unsafe {
        let base = phys_ptr::<u8>(input) as u64;
        // Input control context (32 bytes at 0): add flags A0|A1.
        write_volatile((base + 4) as *mut u32, 0b11);
        // Slot context at 32.
        let sc = base + 32;
        let speed_bits = match speed {
            2 => 1u32, // low
            1 => 2,    // full
            3 => 3,    // high
            4 => 4,    // super
            _ => 2,
        };
        // dword0: route string 0 | speed<<20 | context entries(1)<<27
        write_volatile(sc as *mut u32, (speed_bits << 20) | (1 << 27));
        // dword1: root hub port number in bits 16..24
        write_volatile((sc + 4) as *mut u32, (port as u32) << 16);
        // EP0 context at 64.
        let ep0 = base + 64;
        // dword1: CErr=3 | EP type 4 (control) | max packet << 16
        write_volatile((ep0 + 4) as *mut u32, (3 << 1) | (4 << 3) | ((max_pkt as u32) << 16));
        // dword2: transfer ring dequeue pointer | DCS
        write_volatile((ep0 + 8) as *mut u32, ((ep0_ring as u32) & !0xF) | 1);
        write_volatile((ep0 + 12) as *mut u32, (ep0_ring >> 32) as u32);
        // dword3: average TRB length 8 in bits 16..32
        write_volatile((ep0 + 16) as *mut u32, 8 << 16);
    }
    let ok = ctrl
        .command(slot, input, if bsr { 1 } else { 0 }, TRB_ADDRESS_DEVICE, 2_000_000_000)
        .is_some();
    crate::memory::free_frame(x86_64::structures::paging::PhysFrame::containing_address(
        x86_64::PhysAddr::new(input),
    ));
    ok
}

/// Configure the interrupt IN endpoint (DCI 3..) via Configure Endpoint.
fn configure_interrupt_ep(ctrl: &mut Controller, slot_id: u8, ep_ring: u64, dci: u8, max_pkt: u16, interval: u8) -> bool {
    let input = match alloc_zeroed_frame() {
        Some(p) => p,
        None => return false,
    };
    unsafe {
        let base = phys_ptr::<u8>(input) as u64;
        // A0 (slot) + the endpoint's own bit (A{dci}).
        write_volatile((base + 4) as *mut u32, 1 | (1 << dci));
        let sc = base + 32;
        // Slot context: context entries = dci (highest DCI in use).
        write_volatile(sc as *mut u32, ((dci as u32) << 27) | (4 << 20));
        let ep = base + 32 + (dci as u64) * 32;
        // Interval (exponent) in dword0 bits 16..24.
        write_volatile(ep as *mut u32, (interval as u32) << 16);
        // dword1: CErr=3 | EP type 7 (interrupt IN) | max packet << 16
        write_volatile((ep + 4) as *mut u32, (3 << 1) | (7 << 3) | ((max_pkt as u32) << 16));
        write_volatile((ep + 8) as *mut u32, ((ep_ring as u32) & !0xF) | 1);
        write_volatile((ep + 12) as *mut u32, (ep_ring >> 32) as u32);
        write_volatile((ep + 16) as *mut u32, 8 << 16);
    }
    let ok = ctrl.command(slot_id, input, 0, TRB_CONFIGURE_EP, 2_000_000_000).is_some();
    crate::memory::free_frame(x86_64::structures::paging::PhysFrame::containing_address(
        x86_64::PhysAddr::new(input),
    ));
    ok
}

static mut SLOT_REPORT_PHYS: [Option<u64>; MAX_SLOTS + 1] = [None; MAX_SLOTS + 1];

/// Post one 8-byte interrupt-IN transfer for the slot's HID endpoint.
fn post_int_transfer(ctrl: &mut Controller, slot_id: u8) {
    let Some(s) = ctrl.slot(slot_id).copied() else { return };
    let Some(report_phys) = (unsafe { (*core::ptr::addr_of_mut!(SLOT_REPORT_PHYS))[slot_id as usize] }) else {
        return;
    };
    let idx = s.int_enq;
    let cyc = s.int_cycle as u32;
    // One fixed 8-byte report buffer per slot: the controller writes the
    // HID report there (the Transfer Event's param is the TRB address,
    // not the buffer, so a fixed buffer keeps the read-back simple).
    write_trb(
        s.int_ring_phys,
        idx,
        report_phys,
        8,
        (TRB_NORMAL << 10) | (1 << 2) | cyc, // IOC
    );
    let mut next = idx + 1;
    let mut cycle = s.int_cycle;
    if next == 255 {
        write_trb(s.int_ring_phys, 255, s.int_ring_phys, 0, (TRB_LINK << 10) | ((cycle as u32) << 1) | 1);
        next = 0;
        cycle = !cycle;
    }
    if let Some(s) = ctrl.slot(slot_id) {
        s.int_enq = next;
        s.int_cycle = cycle;
    }
    ctrl.db(slot_id, s.int_dci);
}

/// Map one HID boot-protocol keycode to a char or 0x100..0x103 (arrows).
fn hid_key(k: u8, shift: bool) -> Option<char> {
    let c = match k {
        0x04 => if shift { 'A' } else { 'a' },
        0x05 => if shift { 'B' } else { 'b' },
        0x06 => if shift { 'C' } else { 'c' },
        0x07 => if shift { 'D' } else { 'd' },
        0x08 => if shift { 'E' } else { 'e' },
        0x09 => if shift { 'F' } else { 'f' },
        0x0A => if shift { 'G' } else { 'g' },
        0x0B => if shift { 'H' } else { 'h' },
        0x0C => if shift { 'I' } else { 'i' },
        0x0D => if shift { 'J' } else { 'j' },
        0x0E => if shift { 'K' } else { 'k' },
        0x0F => if shift { 'L' } else { 'l' },
        0x10 => if shift { 'M' } else { 'm' },
        0x11 => if shift { 'N' } else { 'n' },
        0x12 => if shift { 'O' } else { 'o' },
        0x13 => if shift { 'P' } else { 'p' },
        0x14 => if shift { 'Q' } else { 'q' },
        0x15 => if shift { 'R' } else { 'r' },
        0x16 => if shift { 'S' } else { 's' },
        0x17 => if shift { 'T' } else { 't' },
        0x18 => if shift { 'U' } else { 'u' },
        0x19 => if shift { 'V' } else { 'v' },
        0x1A => if shift { 'W' } else { 'w' },
        0x1B => if shift { 'X' } else { 'x' },
        0x1C => if shift { 'Y' } else { 'y' },
        0x1D => if shift { 'Z' } else { 'z' },
        0x1E => if shift { '!' } else { '1' },
        0x1F => if shift { '@' } else { '2' },
        0x20 => if shift { '#' } else { '3' },
        0x21 => if shift { '$' } else { '4' },
        0x22 => if shift { '%' } else { '5' },
        0x23 => if shift { '^' } else { '6' },
        0x24 => if shift { '&' } else { '7' },
        0x25 => if shift { '*' } else { '8' },
        0x26 => if shift { '(' } else { '9' },
        0x27 => if shift { ')' } else { '0' },
        0x28 => '\n',
        0x29 => '\x1b',
        0x2A => '\x08',
        0x2B => '\t',
        0x2C => ' ',
        0x2D => if shift { '_' } else { '-' },
        0x2E => if shift { '+' } else { '=' },
        0x2F => if shift { '{' } else { '[' },
        0x30 => if shift { '}' } else { ']' },
        0x31 => if shift { '|' } else { '\\' },
        0x33 => if shift { ':' } else { ';' },
        0x34 => if shift { '"' } else { '\'' },
        0x35 => if shift { '~' } else { '`' },
        0x36 => if shift { '<' } else { ',' },
        0x37 => if shift { '>' } else { '.' },
        0x38 => if shift { '?' } else { '/' },
        0x52 => '\u{100}', // up
        0x51 => '\u{101}', // down
        0x50 => '\u{102}', // left
        0x4F => '\u{103}', // right
        _ => return None,
    };
    Some(c)
}

/// Process one boot-protocol keyboard report (8 bytes).
fn handle_kbd_report(slot: u8, report: &[u8]) {
    static mut PREV: [[u8; 6]; MAX_SLOTS + 1] = [[0; 6]; MAX_SLOTS + 1];
    let shift = report[0] & 0x22 != 0;
    let keys = &report[2..8];
    let prev = unsafe { (*core::ptr::addr_of_mut!(PREV))[slot as usize] };
    for &k in keys.iter() {
        if k == 0 || prev.contains(&k) {
            continue;
        }
        if let Some(ch) = hid_key(k, shift) {
            // Proof line for the USB path (PS/2 never logs this).
            crate::serial_println!("USB KBD: hid=0x{k:02x} ch={:?}", ch);
            if (ch as u32) < 0x100 {
                crate::wm::on_key_char(ch, false);
            } else {
                crate::wm::on_arrow(match ch as u32 {
                    0x100 => crate::wm::Arrow::Up,
                    0x101 => crate::wm::Arrow::Down,
                    0x102 => crate::wm::Arrow::Left,
                    _ => crate::wm::Arrow::Right,
                });
            }
        }
    }
    unsafe {
        (*core::ptr::addr_of_mut!(PREV))[slot as usize].copy_from_slice(keys);
    }
}

/// Absolute tablet report (6 bytes: buttons, x lo/hi, y lo/hi, wheel).
fn handle_tablet_report(report: &[u8]) {
    let buttons = report[0] & 0x07;
    let x = u16::from_le_bytes([report[1], report[2]]);
    let y = u16::from_le_bytes([report[3], report[4]]);
    // Proof line for the USB path (rate-limited: button edges or 1/s).
    {
        static mut LAST: u64 = 0;
        static mut LAST_B: u8 = 0;
        let now = tsc();
        let last_b = unsafe { *core::ptr::addr_of_mut!(LAST_B) };
        let due = now.wrapping_sub(unsafe { *core::ptr::addr_of_mut!(LAST) }) > 1_500_000_000;
        if buttons != last_b || due {
            unsafe {
                *core::ptr::addr_of_mut!(LAST) = now;
                *core::ptr::addr_of_mut!(LAST_B) = buttons;
            }
            crate::serial_println!("USB TABLET: x={x} y={y} b={buttons}");
        }
    }
    crate::wm::on_tablet_absolute(x as i32, y as i32, buttons);
}

/// Enumerate one connected port: slot, descriptors, config, HID setup.
fn setup_device(ctrl: &mut Controller, port: usize) -> Option<(u8, DeviceKind)> {
    let psc = port_reset(ctrl, port)?;
    let speed = speed_of(psc);
    serial_println!("USB: device on port {port} speed={speed}");
    let slot_id = ctrl.command(0, 0, 0, TRB_ENABLE_SLOT, 2_000_000_000)?;
    let dev_ctx = alloc_zeroed_frame()?;
    unsafe {
        write_volatile(
            (phys_ptr::<u64>(ctrl.dcbaa_phys) as u64 + slot_id as u64 * 8) as *mut u64,
            dev_ctx,
        );
    }
    let ep0_ring = alloc_zeroed_frame()?;
    // Spec sequence: address with the speed default EP0 size, read the
    // device descriptor, then re-address (BSR) with bMaxPacketSize0.
    let max_pkt0: u16 = if speed >= 4 { 512 } else { 8 };
    if !address_device(ctrl, slot_id, speed, port, ep0_ring, max_pkt0, false) {
        return None;
    }
    if let Some(e) = ctrl.slots.iter_mut().find(|e| e.is_none()) {
        *e = Some(Slot {
            id: slot_id,
            port: port as u8,
            speed,
            ep0_ring_phys: ep0_ring,
            ep0_enq: 0,
            ep0_cycle: true,
            int_ring_phys: 0,
            int_enq: 0,
            int_cycle: true,
            int_dci: 0,
            kind: DeviceKind::None,
            hid_report: [0; 8],
            hid_len: 0,
        });
    } else {
        return None;
    }
    // Device descriptor (18 bytes).
    let desc_buf = alloc_zeroed_frame()?;
    let dev = get_descriptor(ctrl, slot_id, 1, 0, desc_buf, 18)?;
    if dev.len() < 18 {
        serial_println!("USB: short device descriptor ({})", dev.len());
        return None;
    }
    let max_pkt = dev[7] as u16;
    serial_println!(
        "USB: device {:04x}:{:04x} class={:02x}/{:02x} maxpkt0={max_pkt}",
        u16::from_le_bytes([dev[8], dev[9]]),
        u16::from_le_bytes([dev[10], dev[11]]),
        dev[4],
        dev[5]
    );
    if max_pkt != max_pkt0 && max_pkt != 0 {
        if !address_device(ctrl, slot_id, speed, port, ep0_ring, max_pkt, true) {
            return None;
        }
    }
    // Configuration descriptor (9 bytes first for wTotalLength).
    let cfg9 = get_descriptor(ctrl, slot_id, 2, 0, desc_buf, 9)?;
    let total = u16::from_le_bytes([cfg9[2], cfg9[3]]) as u16;
    let cfg = get_descriptor(ctrl, slot_id, 2, 0, desc_buf, total.min(4096))?;
    let mut off = 0usize;
    let (mut if_class, mut if_sub, mut hid_if) = (0u8, 0u8, 0u8);
    let (mut ep_addr, mut ep_pkt, mut ep_interval) = (0u8, 0u16, 0u8);
    let mut found_ep = false;
    while off + 2 <= cfg.len() {
        let dlen = cfg[off] as usize;
        let dtype = cfg[off + 1];
        if dlen == 0 || off + dlen > cfg.len() {
            break;
        }
        match dtype {
            4 => {
                if_class = cfg[off + 5];
                if_sub = cfg[off + 6];
                hid_if = cfg[off + 2];
            }
            5 => {
                ep_addr = cfg[off + 2];
                ep_pkt = u16::from_le_bytes([cfg[off + 4], cfg[off + 5]]);
                ep_interval = cfg[off + 6];
                found_ep = true;
            }
            _ => {}
        }
        off += dlen;
    }
    if !found_ep || if_class != 3 {
        serial_println!("USB: not HID with an endpoint (class={if_class})");
        return None;
    }
    // SET_CONFIGURATION 1, then SET_PROTOCOL(boot) on the HID interface.
    if ctrl.control(slot_id, 0x00, 9, 1, 0, 0, None).is_none() {
        return None;
    }
    let _ = ctrl.control(slot_id, 0x21, 0x0B, 0, hid_if as u16, 0, None);
    let kind = if if_sub == 1 {
        DeviceKind::Keyboard
    } else {
        DeviceKind::Tablet
    };
    let ep_num = ep_addr & 0x0F;
    let dci = 2 * ep_num + 1;
    let int_ring = alloc_zeroed_frame()?;
    if !configure_interrupt_ep(ctrl, slot_id, int_ring, dci, ep_pkt, ep_interval) {
        return None;
    }
    let report_phys = alloc_zeroed_frame()?;
    unsafe {
        (*core::ptr::addr_of_mut!(SLOT_REPORT_PHYS))[slot_id as usize] = Some(report_phys);
    }
    if let Some(s) = ctrl.slot(slot_id) {
        s.int_ring_phys = int_ring;
        s.int_dci = dci;
        s.kind = kind;
    }
    serial_println!(
        "USB: {} ready (slot {slot_id}, ep {ep_addr:02x}, pkt {ep_pkt})",
        match kind {
            DeviceKind::Keyboard => "keyboard",
            DeviceKind::Tablet => "tablet",
            DeviceKind::None => "device",
        }
    );
    post_int_transfer(ctrl, slot_id);
    Some((slot_id, kind))
}

/// Poll the event ring once (called from the main loop): handle
/// transfer events, decode HID reports and re-post transfers.
pub fn poll() {
    unsafe {
        let Some(ctrl) = (*core::ptr::addr_of_mut!(CTRL)).as_mut() else {
            return;
        };
        loop {
            let Some((param, status, control)) = ctrl.event_pop() else {
                break;
            };
            let typ = (control >> 10) & 0x3F;
            let slot_id = ((control >> 24) & 0xFF) as u8;
            match typ {
                TRB_TRANSFER_EVT => {
                    let code = (status >> 24) & 0xFF;
                    let ep = ((control >> 16) & 0x1F) as u8;
                    let Some(s) = ctrl.slot(slot_id).copied() else { continue };
                    let _ = code;
                    if ep == s.int_dci {
                        if code == 1 || code == 13 {
                            let _ = param;
                            if let Some(rp) = (*core::ptr::addr_of_mut!(SLOT_REPORT_PHYS))[slot_id as usize] {
                                let mut rep = [0u8; 8];
                                for (i, r) in rep.iter_mut().enumerate() {
                                    *r = read_volatile((phys_ptr::<u8>(rp) as u64 + i as u64) as *const u8);
                                }
                                match s.kind {
                                    DeviceKind::Keyboard => handle_kbd_report(slot_id, &rep),
                                    DeviceKind::Tablet => handle_tablet_report(&rep),
                                    DeviceKind::None => {}
                                }
                            }
                        }
                        post_int_transfer(ctrl, slot_id);
                    }
                }
                TRB_PORT_STATUS_CHANGE => {
                    let port = ((param >> 24) & 0xFF) as usize;
                    serial_println!("USB: port {port} status change event");
                }
                _ => {}
            }
        }
    }
}

pub fn present() -> bool {
    unsafe { (*core::ptr::addr_of_mut!(CTRL)).is_some() }
}

pub fn init() -> bool {
    unsafe {
        if (*core::ptr::addr_of_mut!(CTRL)).is_some() {
            return true;
        }
    }
    let Some(dev) = crate::pci::find_by_class(0x0C, 0x03) else {
        serial_println!("USB: no xHCI controller");
        return false;
    };
    if dev.prog_if != 0x30 {
        serial_println!("USB: class 0C/03 but prog-if {:#x} (not xHCI)", dev.prog_if);
        return false;
    }
    crate::pci::enable_mem_dma(dev.bus, dev.dev, dev.func);
    let bar0 = (dev.bar[0] & 0xFFFF_FFF0) as u64 | ((dev.bar[1] as u64) << 32);
    let mmio = crate::memory::map_mmio(bar0, 64);
    let caplen = (r32(mmio, 0) & 0xFF) as u64;
    let hcsparams1 = r32(mmio, 4);
    let max_slots = ((hcsparams1 & 0xFF) as usize).min(MAX_SLOTS);
    let max_ports = ((hcsparams1 >> 24) & 0xFF) as usize;
    let db_off = (r32(mmio, 0x14) & !3) as u64;
    let rt_off = (r32(mmio, 0x18) & !0x1F) as u64;
    serial_println!(
        "USB: xHCI at PCI {}:{}.{} BAR0=0x{bar0:x} caplen={caplen} slots={max_slots} ports={max_ports}",
        dev.bus, dev.dev, dev.func
    );
    // Stop, then reset (HCRST), waiting for CNR to clear.
    w32(mmio, caplen, r32(mmio, caplen) & !1);
    let start = tsc();
    while r32(mmio, caplen) & 1 != 0 && tsc().wrapping_sub(start) < 1_000_000_000 {}
    w32(mmio, caplen, 2);
    let start = tsc();
    loop {
        let v = r32(mmio, caplen);
        if v & 2 == 0 && v & 0x800 == 0 {
            break;
        }
        if tsc().wrapping_sub(start) > 2_000_000_000 {
            serial_println!("USB: controller reset timeout");
            return false;
        }
    }
    w32(mmio, caplen + 0x38, max_slots as u32); // CONFIG: MaxSlotsEn
    let Some(dcbaa) = alloc_zeroed_frame() else { return false };
    w64(mmio, caplen + 0x30, dcbaa); // DCBAAP
    let Some(cmd_ring) = alloc_zeroed_frame() else { return false };
    w64(mmio, caplen + 0x18, cmd_ring | 1); // CRCR (RCS=1)
    let Some(erst) = alloc_zeroed_frame() else { return false };
    let Some(evt_ring) = alloc_zeroed_frame() else { return false };
    unsafe {
        write_volatile(phys_ptr::<u64>(erst), evt_ring);
        write_volatile((phys_ptr::<u32>(erst) as u64 + 8) as *mut u32, EVT_TRBS as u32);
    }
    // Interrupter 0: no interrupts, ERSTSZ=1, ERSTBA, ERDP.
    w32(mmio, rt_off + 0x28, 1);
    w64(mmio, rt_off + 0x30, erst);
    w64(mmio, rt_off + 0x38, evt_ring);
    w32(mmio, rt_off + 0x20, 2); // IMAN: clear IP, IE=0
    w32(mmio, caplen + 4, r32(mmio, caplen + 4) | 0x8); // clear EINT
    w32(mmio, caplen, 1); // run (RS)
    let start = tsc();
    while r32(mmio, caplen + 4) & 0x800 != 0 {
        if tsc().wrapping_sub(start) > 2_000_000_000 {
            serial_println!("USB: controller start timeout");
            return false;
        }
    }
    let mut ctrl = Controller {
        mmio,
        caplen,
        max_slots,
        max_ports,
        db_off,
        rt_off,
        cmd_phys: cmd_ring,
        cmd_enq: 0,
        cmd_cycle: true,
        evt_phys: evt_ring,
        evt_deq: 0,
        evt_cycle: true,
        erst_phys: erst,
        dcbaa_phys: dcbaa,
        slots: [None; MAX_SLOTS],
    };
    let mut found = 0;
    for port in 1..=max_ports {
        let psc = portsc(&ctrl, port);
        if psc == 0xFFFF_FFFF {
            continue; // no register implemented for this port
        }
        if psc & 1 != 0 {
            serial_println!("USB: port {port} PORTSC=0x{psc:08x}");
        }
        if psc & PORT_CCS != 0 {
            match setup_device(&mut ctrl, port) {
                Some((_, kind)) => {
                    if kind != DeviceKind::None {
                        found += 1;
                    }
                }
                None => serial_println!("USB: port {port} setup failed"),
            }
        }
    }
    serial_println!("USB: xHCI ready, {found} HID device(s)");
    unsafe {
        *core::ptr::addr_of_mut!(CTRL) = Some(ctrl);
    }
    true
}
