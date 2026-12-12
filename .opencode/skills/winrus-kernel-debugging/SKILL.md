---
name: winrus-kernel-debugging
description: WinRus kernel debugging — serial-log first, bounded waits, emulated PCI device bring-up checklist (bus mastering, reset, DMA rings, physical addresses), and QEMU tracing/pcap inspection instead of guest debug prints.
---

# WinRus kernel debugging

## Principles

- The serial log (`winrus-serial.log` via `-serial file:` in the
  harness) is the first evidence source. Kernel faults are reported
  by the IDT handlers; a silent log usually means the guest never
  booted (check QEMU's own stderr first — a bad `-device` argument
  exits QEMU before the guest starts).
- **Never trust remembered register bit positions.** Fetch the
  emulator source for the exact device (QEMU `hw/net/e1000.c`,
  `e1000x_regs.h`, `hw/ide/ahci.c`, `ahci-internal.h`) and compute
  values from the `#define`s. Two Stage 15/16 bugs came from
  off-by-one register offsets and wrong bit positions recalled
  from memory.
- Bounded waits everywhere; a missing device must degrade, never
  hang boot. Prefer TSC deadlines over MMIO/port poll *counts*:
  under WHPX each MMIO or port-I/O access is a VM exit, so
  "300k polls" can mean tens of seconds, while a TSC deadline
  (`rdtsc` + budget) breaks out promptly. Poll fast-exit only.
- Prefer host-side evidence (QEMU traces, pcap, monitor `info`)
  over temporary guest debug prints. If you add temporary
  instrumentation, remove **all** of it before committing.

## Emulated PCI device bring-up checklist

Work through this order for any new PCI device (AHCI, NIC, sound,
USB host, …); most "device does nothing" bugs are steps 1–2 or 5:

1. **PCI command register**: set Memory Space (bit1) and Bus Master
   Enable (bit2) *for this device specifically* (`pci::
   enable_mem_dma(bus,dev,func)`), and verify by reading the
   command register back (0x04). DMA rings/PACKETS never leave
   the device if bus mastering is off, and (unlike MMIO reads)
   nothing looks wrong in registers.
2. **Reset**: assert the device reset bit, poll for self-clear
   (bounded), mask all interrupts (e.g. e1000 `IMC=0xFFFFFFFF`),
   clear descriptor/filter tables (e1000 MTA), *then* set
   link-up/control bits by read-modify-write so reset defaults
   you want are preserved. Verify the reset bit number in the
   header (e1000 `CTRL_RST` is bit **26**, not a low bit).
3. **RX path first**: ring base registers hold **physical**
   addresses; length multiple of 128 and of descriptor size;
   head/tail initial values per spec (e1000: `RDH=0, RDT=N-1`);
   each descriptor's buffer field is a physical address;
   RAH/RA receive-address valid bit set (e1000 `RAH_AV` bit31);
   receive enable + broadcast accept bits exact from the header
   (e1000 `RCTL = EN(0x02) | BAM(0x8000) | SECRC(0x04000000)` =
   `0x04008002` for 2048-byte buffers).
4. **TX path**: ring in one physically contiguous, 16-byte-aligned
   allocation (one allocator frame works); `TDH=TDT=0` *before*
   enabling; `TDLEN` multiple of 128; inter-packet gap register
   set (e1000 `TIPG=0x0060200A`); then the control register.
   **e1000 TCTL lesson (Stage 16)**: `EN` is bit1 (0x02), `BCE`
   bit2, `PSP` (pad short packets) bit3 (0x08), CT bits 4–7,
   COLD bits 12–21. Correct value used: `0x000400FA`
   (EN|PSP|CT=0xF<<4|COLD=0x40<<12). With EN clear, QEMU's
   `start_xmit` returns "tx disabled" and TDH never advances —
   descriptors and DD bits look perfect, nothing is sent.
5. **Per-packet**: data copied to the *physical* buffer address
   from the descriptor (never a virtual/heap pointer); command
   bits exact (e1000 TX legacy `EOP|IFCS|RS = 0x0B` in the cmd
   byte); a `SeqCst` fence before writing the tail register;
   poll the DD **status byte** (offset 12 in legacy TX desc,
   offset 12+8=… verify from the descriptor struct in the
   header) with a TSC deadline. TDH stuck at 0 ⇒ hardware never
   consumed a descriptor: re-check steps 1, 2 and enable bits
   before touching descriptor contents.
6. **MMIO mapping**: map device BARs uncached
   (`PageTableFlags::NO_CACHE`) into the kernel tables; RAM-only
   offset mappings do not cover MMIO BARs beyond RAM.

## AHCI notes (Stage 15, learned the hard way)

- Port register offsets: `PxCLB 0x00, PxFB 0x08, PxIS 0x10,
  PxIE 0x14, PxCMD 0x18, PxTFD 0x20, PxSIG 0x24, PxSSTS 0x28,
  PxSCTL 0x2C, PxSERR 0x30, PxSACT 0x34, PxCI 0x38` (index × 4
  from `enum AHCIPortReg` in QEMU `ahci-internal.h`).
- `PxSIG` only becomes the SATA signature (0x101) **after** the
  FIS-receive engine starts (HBA sends the initial D2H FIS on
  `PxCMD.FRE`); before that it reads 0xFFFFFFFF. Check SIG
  *after* engine start, not before.
- QEMU computes `PxSSTS` from block-backend presence, so a
  correct read is 0x113 when a drive is attached; persistent 0
  means wrong offsets or no attachment (check with the QEMU
  monitor `info qtree`/`info block`).

## QEMU-side inspection (prefer this over guest prints)

- `qemu-system-x86_64 -trace help` lists trace events; for e1000
  this build exposes `e1000_receiver_overrun`, `e1000x_rx_*`,
  `e1000x_link_negotiation_*`, `e1000e_core_*`, … Enable with
  `-trace 'e1000x_*'` / `-trace 'e1000_receiver_overrun'` and
  watch RX filtering/link decisions host-side. AHCI has
  `ahci_*` events similarly.
- Packet capture: the runner supports `QEMU_NETDUMP=1`
  (`-netdev user,id=n0 -device e1000,netdev=n0 -object
  filter-dump,id=d0,netdev=n0,file=net.pcap -d guest_errors`).
  Open `net.pcap` afterwards to confirm frames leave the NIC
  with correct Ethernet/IP/UDP headers (e.g. DHCP DISCOVER:
  dst ff:ff:ff:ff:ff:ff, src our MAC, IP 0.0.0.0 →
  255.255.255.255, UDP 68→67, broadcast flag 0x8000 in the
  BOOTP header at offset 10, IP header checksum valid).
- Monitor (`-monitor stdio`): `info block`, `info qtree`,
  `info pci` confirm attachment/bus naming before debugging
  guest code (e.g. AHCI bus is `ahci0.0` when `id=ahci0`).
- Guest-error log: `-d guest_errors` surfaces misaligned or
  unimplemented register accesses from the device models.

## Networking bring-up order (when TX works but DHCP doesn't)

1. Confirm the DISCOVER leaves (pcap). Wrong dst MAC/broadcast
   flags or a bad IP checksum usually show up there first.
2. Confirm RX: a SNAPSHOT of the ring — descriptor DD bits and
   RDH movement; `e1000x_rx_*` traces show filter drops
   (link down, rx disabled, vlan/ucast mismatch).
3. Then protocol logic: BOOTP fixed header is 236 bytes +
   4-byte cookie; options start at offset 240; `ciaddr` is at
   offset 12 in REQUEST; yiaddr at 16 in replies; xid must
   round-trip.
