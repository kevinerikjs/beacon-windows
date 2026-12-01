# Windows test VM (BEAM-75)

Windows 11 ARM64 in VMware Fusion (free) on the lab MacBook, installed with no clicks and
reached over SSH. For testing Beacon for Windows. It has no GPU video encoder and can't run
the ViGEmBus controller driver, so those parts need a real PC or a rented GPU box.

On the lab: `~/vms/win11/` (VM, ISO, `vm-password.txt`), SSH alias `ssh beaconwin`
(key `~/.ssh/beamwin`, user `beam`). The VM is bridged, so phones on the LAN reach it too.

## Rebuild it
1. ISO: Microsoft's download page blocks scripts, so it was built from Microsoft's Windows
   Update files with the UUP dump converter in a throwaway Docker container (Windows 11 25H2
   ARM64 Pro en-US), then rebuilt with `efi/microsoft/boot/efisys_noprompt.bin` as the EFI boot
   image so it boots without "Press any key":
   `mkisofs -iso-level 3 -J -joliet-long -udf -D -N -relaxed-filenames -allow-lowercase -V WIN11_ARM64 -eltorito-platform efi -b efi/microsoft/boot/efisys_noprompt.bin -no-emul-boot -o win11.iso <mounted ISO>`
   (`mkisofs` ships inside Fusion: `/Applications/VMware Fusion.app/Contents/Library/mkisofs`).
2. Config CD (`cfg.iso`, label BEAMCFG): `autounattend.xml` (put the password in for
   `__VM_PASSWORD__`), `setup.ps1`, `authorized_keys`, `OpenSSH-ARM64.msi` (Win32-OpenSSH
   v9.8.3.0) and `drivers/` (unzipped from Fusion's `isoimages/arm64/drivers-arm64.zip`, so
   the network works during Setup).
3. `win11.vmx`: made from `vmcli VM Create -c arm-windows11-64` (a hand-written one lacked the
   PCIe root ports and failed with "No PCIe slot available for Ethernet0"), plus the disks.
4. Start with `vmrun -T fusion start win11.vmx nogui` (Fusion must have been opened once).
   Setup, the first-logon script and a reboot take about 20 minutes.

## Driving the screen
`vmcli … MKS captureScreenshot out.png` takes a screenshot. Keys go in over the VM's VNC
server (localhost:5971 only) with `vnckeys.py 5971 win text:powershell enter`; `vmcli`'s own
key events don't reach the guest.
