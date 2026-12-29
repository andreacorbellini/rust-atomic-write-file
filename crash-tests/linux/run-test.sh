#!/bin/bash

set -o errexit
set -o nounset
set -o pipefail

status=$'\e[1;32m'
error=$'\e[1;31m'
reset=$'\e[0m'

qemu=qemu-system-$(uname -m)
kernel=/boot/vmlinuz-$(uname -r)
modules=/lib/modules/$(uname -r)

busybox=
init_script=init.sh

filesystem_type=ext4
cargo_features=

build_dir=build
initramfs_build_dir=$build_dir/rootfs
initramfs=$build_dir/rootfs.img
testfs=$build_dir/testfs.img
output=$build_dir/output.txt
target=$(uname -m)-unknown-linux-gnu
test_bin=$build_dir/cargo/$target/release/atomic-write-file-test

options=$(getopt --name "$0" --options f:b:F: --long filesystem-type:,busybox:,cargo-features: -- "$@")

eval set -- "$options"

while true; do
  case "$1" in
    -f|--filesystem-type)
      filesystem_type=$2
      shift 2
      ;;
    -b|--busybox)
      busybox=$2
      shift 2
      ;;
    -F|--cargo-features)
      cargo_features=$2
      shift 2
      ;;
    --)
      shift
      break
      ;;
  esac
done

if [[ $# -ne 0 ]]; then
  echo "$0: extra arguments: $*" >&2
  exit 1
fi

cd "$(dirname "$(readlink -f "$0")")"

#
# Find a statically linked version of BusyBox (if any)
#

if [[ -z "$busybox" ]]; then
  for candidate in /usr/bin/busybox /usr/bin/busybox-static; do
    if readelf -h "$candidate" 2>/dev/null | grep -q 'Type:\s*EXEC'; then
      busybox="$candidate"
      break
    fi
  done

  if [[ -z "$busybox" ]]; then
    echo "$0: no statically-linked version of BusyBox found" >&2
    exit 1
  fi
fi

#
# Compile the test binary running atomic-write-file
#
# This needs to be a statically-linked binary because the root filesystem won't
# ship with libc
#

echo " ${status}Compiling${reset} static binary at $test_bin"
export RUSTFLAGS='-C target-feature=+crt-static -C relocation-model=static'
export CARGO_TARGET_DIR=$build_dir/cargo
cargo build --release --features "$cargo_features" --target "$target"

#
# Create the root filesystem and put it into an initramfs
#
# The root filesystem contains:
# - busybox (to provide /bin/sh and other basic tools)
# - the test binary
# - an init script
# - kernel modules (to support non-builtin filesystems like btrfs)
#

echo "  ${status}Building${reset} initramfs at $initramfs"
echo "  Using busybox at $busybox"
echo "  Using modules at $modules"
echo "  Using $init_script as /sbin/init"

rm -rf "$initramfs" "$initramfs_build_dir"

echo "  ${status}Creating${reset} filesystem"

mkdir -p \
  "$initramfs_build_dir/bin" \
  "$initramfs_build_dir/dev" \
  "$initramfs_build_dir/lib" \
  "$initramfs_build_dir/proc" \
  "$initramfs_build_dir/sbin" \
  "$initramfs_build_dir/sys" \
  "$initramfs_build_dir/test" \
  "$initramfs_build_dir/usr"

ln -s ../bin "$initramfs_build_dir/usr/bin"
ln -s ../lib "$initramfs_build_dir/usr/lib"

cp "$init_script" -T "$initramfs_build_dir/sbin/init"
cp "$test_bin" -t "$initramfs_build_dir/bin"
cp "$busybox" -t "$initramfs_build_dir/bin"
"$busybox" --install -s "$initramfs_build_dir/bin"

echo "    ${status}Adding${reset} uncompressed kernel modules"

include_mods=( "$filesystem_type" )
mkdir -p "$initramfs_build_dir/lib/modules/$(uname -r)"

for mod in "${include_mods[@]}"; do
  while read -r mod_src_path; do
    mod_dst_path=$initramfs_build_dir/lib/modules/$(uname -r)/$(basename "$mod_src_path")
    case "$mod_src_path" in
      *.ko.gz)  gunzip -c "$mod_src_path" > "${mod_dst_path%.gz}"  ;;
      *.ko.xz)  unxz   -c "$mod_src_path" > "${mod_dst_path%.xz}"  ;;
      *.ko.zst) unzstd -c "$mod_src_path" > "${mod_dst_path%.zst}" ;;
      *)        cat       "$mod_src_path" > "$mod_dst_path"        ;;
    esac
  done < <(modprobe --show-depends "$mod" | grep ^insmod | cut -d' ' -f2)
done

depmod --basedir="$initramfs_build_dir"

echo "  ${status}Creating${reset} squashfs file"

mksquashfs "$initramfs_build_dir" "$initramfs"

#
# Create the filesystem used for testing
#

echo "  ${status}Creating${reset} test $filesystem_type filesystem at $testfs"

dd if=/dev/zero of="$testfs" bs=1M count=300
"mkfs.$filesystem_type" "$testfs"

#
# Run the virtual machine
#
# This will create a file with atomic-write-file and then trigger a kernel
# panic
#

echo "   ${status}Running${reset} virtual machine to write test file"
echo "       Using qemu at $qemu"
echo "     Using kernel at $kernel"
echo "  Using initramfs at $initramfs"

"$qemu" \
  -cpu max -m 4096 \
  -kernel "$kernel" \
  -append "root=/dev/sda ro panic=-1 console=ttyS0 quiet test.fs=$filesystem_type" \
  -drive "index=0,media=disk,format=raw,file=$initramfs" \
  -drive "index=1,media=disk,format=raw,file=$testfs" \
  -no-reboot \
  -nographic \
  | tr -d '\r' | cat -v

#
# Run the virtual machine, again, to verify the file contents
#
# We could avoid spawning a virtual machine by using tools like debugfs, but
# these tools are not available for all filesystem types (or at least I'm not
# aware of them).
#

echo "${status}Re-running${reset} virtual machine to verify test file contents"
echo "       Using qemu at $qemu"
echo "     Using kernel at $kernel"
echo "  Using initramfs at $initramfs"

"$qemu" \
  -cpu max -m 4096 \
  -kernel "$kernel" \
  -append "root=/dev/sda ro panic=-1 console=ttyS0 quiet test.fs=$filesystem_type test.verify" \
  -drive "index=0,media=disk,format=raw,file=$initramfs" \
  -drive "index=1,media=disk,format=raw,file=$testfs" \
  -no-reboot \
  -nographic \
  | tee "$output" \
  | tr -d '\r' | cat -v

if [[ $(sed -n '/-----/, /-----/p' "$output" | xxd -r) = hello ]]; then
  echo "   ${status}Success${reset}"
else
  echo "   ${error}Failure${reset}"
  exit 1
fi
