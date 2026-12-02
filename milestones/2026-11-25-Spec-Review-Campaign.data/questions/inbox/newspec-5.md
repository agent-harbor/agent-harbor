<!-- cspell:ignore Qubes ROSHM newspec -->

Priority: high (new specification)

# newspec-5. Which isolation technology is ReproOS hardened mode built on?

**Question.** Hardened mode isolates activities in hardware-virtualised domains "with techniques
similar to those employed by the QubesOS project" (ROSHM-AREQ3). Xen as in Qubes, KVM with a
minimal virtual-machine monitor per domain, or both?

**Blocks.** reprobuild-pm `spec/ReproOS-Hardened-Mode.md` § "Isolation technique" (and the host
composition in § "The host domain"); `spec/ReproOS-Hardened-Mode-Threat-Model.md` §5 and §8;
`milestones/ReproOS-Hardened-Mode.milestones.org` ROSHM-M0 and ROSHM-M1 (substrate measurement).
The domain model and inter-domain channels do not depend on the answer.

**Options.**

1. **Xen, as Qubes OS.** Small type-1 hypervisor, the longest record as a desktop isolation base.
   Weak laptop support (suspend, power management, new hardware), high memory overhead, and a
   boot path outside ReproOS's UKI measured-boot design (Remote Attestation §4.2).
2. **KVM with a minimal Rust VMM per domain (recommended)** (cloud-hypervisor or crosvm class, as
   in Spectrum OS and ChromeOS). The host is an ordinary ReproOS kernel with its hardware support
   and measured boot; Wayland forwarding between guest and host exists. The host Linux kernel
   with KVM is in the trusted base, far larger than Xen; mitigated by moving network and USB
   drivers into device domains and confining every monitor process.
3. **A hybrid supporting both.** Two substrates to build, test and attest, for a choice most users
   cannot make.

**Drafted wording (option 2),** replacing the decision block: "Hardened mode runs each domain as a
KVM guest under its own confined minimal Rust virtual-machine monitor. The host kernel keeps only
what the host domain needs; network and USB drivers run in device domains. The specific monitor
is settled by ROSHM-M1's measurements."
