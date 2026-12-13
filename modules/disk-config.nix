# Disko layout for a DigitalOcean droplet (single virtio disk, BIOS boot).
#
#   - 1 MiB BIOS boot partition (GRUB on GPT)
#   - `/var/lib/multimeter-work`: bounded scratch for job checkouts, caches,
#     results and the workers' Podman storage. A runaway job fills this, not /.
#   - Remainder: ext4 root
#
# The scratch size is a per-host option because resizing it later means
# reinstalling. nixos-anywhere ERASES the disk; it is not an update command.
{ config, ... }:
{
  disko.devices.disk.main = {
    type    = "disk";
    device  = "/dev/vda";
    content = {
      type = "gpt";
      partitions = {
        boot = {
          priority = 1;
          size     = "1M";
          type     = "EF02";
        };

        work = {
          priority = 2;
          size     = config.multimeter.workDiskSize;
          content = {
            type         = "filesystem";
            format       = "ext4";
            mountpoint   = "/var/lib/multimeter-work";
            mountOptions = [ "nodev" "nosuid" "noatime" ];
          };
        };

        root = {
          priority = 3;
          size     = "100%";
          content = {
            type       = "filesystem";
            format     = "ext4";
            mountpoint = "/";
          };
        };
      };
    };
  };
}
