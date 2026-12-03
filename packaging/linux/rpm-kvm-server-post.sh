# Load uinput and apply the udev rule now, not only after a reboot.
modprobe uinput 2>/dev/null || true
if command -v udevadm >/dev/null 2>&1; then
  udevadm control --reload-rules 2>/dev/null || true
  udevadm trigger --sysname-match=uinput 2>/dev/null || true
fi
echo "kvm-server: add each user who runs it to the input group"
echo "  (sudo usermod -aG input <user>), then log out and back in."
echo "  Members of the input group can read every keystroke."
