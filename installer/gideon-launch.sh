#!/bin/sh
# Launch the gideon browse UI full-screen on a Kobo device (from NickelMenu).
#
# Nickel (the stock Kobo UI) owns the framebuffer and the touch screen, so it
# must be stopped before gideon can draw. When gideon exits we restart nickel
# IN PLACE (the same dance KOReader's nickel.sh does) instead of rebooting:
# a reboot reliably brought nickel back, but cost the user a full boot every
# time they left the app. The reboot is kept as a fallback for when nickel
# refuses to come up.
set -u

# --- NickelMenu protection ------------------------------------------------
# Verified against the source (NickelHook nh.c + NickelMenu nickelmenu.cc):
#   * nh_init is a shared-library constructor, so it runs when nickel's Qt
#     plugin loader dlopens /usr/local/Kobo/imageformats/libnm.so during
#     startup (install path: NickelHook.mk, KOBOROOT rule).
#   * nh_failsafe_create renames libnm.so -> libnm.so.failsafe ("parks" it).
#   * At the END of nh_init — on the success AND the error path — a detached
#     thread is scheduled that sleeps failsafe_delay (NickelMenu: 3 s) and
#     renames the library back.
#   * If nickel dies before that thread fires, the library stays parked and
#     NickelMenu is simply absent on the next boot ("uninstalled itself").
#     Nothing but that thread — or us — ever restores it.
#   * The one case nothing in this script can heal: the DEVICE goes down
#     inside that window (the reboot on exit with a Bluetooth device
#     connected, koreader/koreader#12739, lands exactly there, while nickel
#     brings its stack up). For that, the library is staged as a KoboRoot.tgz
#     before nickel restarts — the firmware unpacks it early in the next
#     boot, before nickel, which is precisely how NickelMenu is installed in
#     the first place — and the staged copy is removed once the window has
#     passed safely. A KoboRoot.tgz that is not ours (a firmware or
#     NickelMenu update waiting to install) is never touched.
# Paths are overridable only so ci/launch_nm_test.sh can run these on a
# fake root; on the device they are always the defaults.
NM_LIB=${GIDEON_NM_LIB:-/usr/local/Kobo/imageformats/libnm.so}
NM_RESCUE=${GIDEON_NM_RESCUE:-/mnt/onboard/.kobo/KoboRoot.tgz}
NM_RESCUE_MARK=${GIDEON_NM_RESCUE_MARK:-/mnt/onboard/.adds/gideon/nm-rescue.md5}
LAUNCH_LOG=${GIDEON_LAUNCH_LOG:-/mnt/onboard/.adds/gideon/launch.log}

# One line of evidence per step, so a NickelMenu that vanished leaves a
# trail: what the library looked like at each point. Kept small.
nm_log() {
    if [ -f "$LAUNCH_LOG" ] && [ "$(wc -c <"$LAUNCH_LOG" 2>/dev/null || echo 0)" -gt 65536 ]; then
        tail -n 200 "$LAUNCH_LOG" >"$LAUNCH_LOG.tmp" 2>/dev/null && mv "$LAUNCH_LOG.tmp" "$LAUNCH_LOG"
    fi
    lib=absent
    [ -e "$NM_LIB" ] && lib=present
    parked=no
    [ -e "$NM_LIB.failsafe" ] && parked=yes
    rescue=none
    [ -e "$NM_RESCUE" ] && rescue=staged
    echo "$(date '+%Y-%m-%d %H:%M:%S' 2>/dev/null) $1: libnm=$lib parked=$parked rescue=$rescue" \
        >>"$LAUNCH_LOG" 2>/dev/null
}

# Restore a library the failsafe left parked (nickel died inside the
# window, so NickelMenu never got to rename it back). Without this,
# NickelMenu has silently uninstalled itself come the next boot.
nm_failsafe_heal() {
    if [ -e "$NM_LIB.failsafe" ] && [ ! -e "$NM_LIB" ]; then
        mv "$NM_LIB.failsafe" "$NM_LIB" 2>/dev/null
        sync
    elif [ -e "$NM_LIB.failsafe" ]; then
        # Both present: NickelHook renames one into the other, so the two
        # never coexist inside a live window. This is a leftover (say, a
        # rescue boot reinstalled the library beside it), and left alone it
        # would hold up the launch guard below for its whole timeout.
        rm -f "$NM_LIB.failsafe"
        sync
    fi
}

# Whether the staged KoboRoot.tgz is the one we wrote.
nm_rescue_is_ours() {
    [ -e "$NM_RESCUE" ] && [ -e "$NM_RESCUE_MARK" ] &&
        [ "$(md5sum <"$NM_RESCUE" | cut -d' ' -f1)" = "$(cat "$NM_RESCUE_MARK")" ]
}

# Stage NickelMenu's library to be reinstalled by the next boot, in case
# the device goes down while nickel's failsafe has it parked. Does nothing
# when NickelMenu is not installed, or when someone else's KoboRoot.tgz is
# already waiting.
nm_stage_rescue() {
    [ -e "$NM_LIB" ] || return 0
    if [ -e "$NM_RESCUE" ] && ! nm_rescue_is_ours; then
        return 0
    fi
    work=$(mktemp -d 2>/dev/null) || return 0
    lib_dir=$(dirname "$NM_LIB")
    # Packed the way NickelHook packs its own KoboRoot.tgz: one file entry,
    # no directory entries (unpacking those over / would reset the system
    # folders' modes), mode 0644. We run as root, so the copy is root's.
    mkdir -p "$work/${lib_dir#/}" &&
        cp "$NM_LIB" "$work/${lib_dir#/}/" &&
        chmod 0644 "$work/${NM_LIB#/}" &&
        mkdir -p "$(dirname "$NM_RESCUE")" "$(dirname "$NM_RESCUE_MARK")" &&
        (cd "$work" && tar czf "$NM_RESCUE.part" "${NM_LIB#/}") &&
        mv "$NM_RESCUE.part" "$NM_RESCUE" &&
        md5sum <"$NM_RESCUE" | cut -d' ' -f1 >"$NM_RESCUE_MARK"
    rm -rf "$work" "$NM_RESCUE.part" 2>/dev/null
    sync
}

# The window passed: take back our staged copy (never anyone else's).
nm_clear_rescue() {
    if nm_rescue_is_ours; then
        rm -f "$NM_RESCUE"
    fi
    rm -f "$NM_RESCUE_MARK"
    sync
}

# Sourced by the test suite for the functions above only.
# Whether nickel's failsafe can still be armed: the library is parked, or
# nickel is young enough that it may not have been loaded (and parked) yet.
nm_failsafe_armed() {
    # The parked library is the authoritative marker when present…
    [ -e "$NM_LIB.failsafe" ] && return 0
    # …and nickel's process age covers NickelMenu versions whose failsafe
    # works differently: field 22 of /proc/<pid>/stat is the start time in
    # clock ticks (100 Hz on these kernels).
    pid=$(pidof -s nickel) || return 1
    age=$(awk -v up="$(cut -d' ' -f1 /proc/uptime)" \
        '{print int(up - $22 / 100)}' "/proc/$pid/stat" 2>/dev/null)
    [ -n "$age" ] && [ "$age" -lt 25 ]
}

# The failsafe window after a nickel (re)start is still open, or nickel is
# gone: either way the rescue copy is still needed.
nm_window_open() {
    nm_failsafe_armed || ! pidof nickel >/dev/null 2>&1
}

if [ "${GIDEON_LAUNCH_FUNCTIONS_ONLY:-}" = 1 ]; then
    # shellcheck disable=SC2317 # return when sourced, exit when run
    return 0 2>/dev/null || exit 0
fi

GIDEON_DATA_DIR=/mnt/onboard/.adds/gideon/data
export GIDEON_DATA_DIR

# gideon leaves this marker when an in-app update replaces this script: it
# tells gideon that the launcher waiting for it is an OLDER copy. This copy
# is current, so clear it (see LAUNCHER_STALE_MARKER in manga.rs).
rm -f /mnt/onboard/.adds/gideon/bin/.launcher-stale

# Flush pending writes before we take over (KOReader does the same).
sync

# The per-device touch profile keys off the Kobo PRODUCT codename; if
# the environment didn't carry it, re-derive it the way KOReader does.
if [ -z "${PRODUCT:-}" ]; then
    PRODUCT="$(/bin/kobo_config.sh 2>/dev/null)"
    export PRODUCT
fi

# Re-derive the env nickel needs BEFORE stopping it, from the same sources
# the boot scripts (rcS) and KOReader's koreader.sh use. Launched from
# NickelMenu we normally inherit all of this from nickel itself; the
# fallbacks cover launchers with a scrubbed environment.
#
# PLATFORM picks the relaunch behavior (udevadm trigger) below.
if [ -z "${PLATFORM:-}" ]; then
    # shellcheck disable=SC2046 # word-splitting the VAR=value is the point
    export $(grep -s -e '^PLATFORM=' "/proc/$(pidof -s udevd)/environ" 2>/dev/null)
fi
if [ -z "${PLATFORM:-}" ]; then
    PLATFORM="freescale"
    if dd if="/dev/mmcblk0" bs=512 skip=1024 count=1 2>/dev/null | grep -q "HW CONFIG"; then
        CPU="$(ntx_hwconfig -s -p /dev/mmcblk0 CPU 2>/dev/null)"
        PLATFORM="${CPU}-ntx"
    fi
    if [ "${PLATFORM}" != "freescale" ] && [ ! -e "/etc/u-boot/${PLATFORM}/u-boot.mmc" ]; then
        PLATFORM="ntx508"
    fi
    export PLATFORM
fi
# INTERFACE: nickel's Wi-Fi handling expects it (eth0 is what rcS hardcoded
# for years; the fallback matches KOReader's).
if [ -z "${INTERFACE:-}" ]; then
    INTERFACE="eth0"
    export INTERFACE
fi

# Restart nickel in place, ported from KOReader's platform/kobo/nickel.sh:
# recreate the hardware-status FIFO, hand the sdcard back, then relaunch
# the stock stack. We deliberately do NOT tear down Wi-Fi here: KOReader
# unloads the module with per-chipset power-off dances that are riskier
# than letting nickel reconcile the interface state itself.
restart_nickel() {
    export LD_LIBRARY_PATH="/usr/local/Kobo"
    # Qt audio sinks, exported by rcS on FW 4.28+ (harmless earlier).
    export QT_GSTREAMER_PLAYBIN_AUDIOSINK=alsasink
    export QT_GSTREAMER_PLAYBIN_AUDIOSINK_DEVICE_PARAMETER=bluealsa:DEV=00:00:00:00:00:00
    cd / || return 1

    # Recreate Nickel's FIFO ourselves, like rcS does: udev *will* write
    # to it, and nickel must process what lands there.
    rm -f /tmp/nickel-hardware-status
    mkfifo /tmp/nickel-hardware-status

    sync

    # Hand the sdcard back: unmount it ourselves or nickel shows an
    # "unrecognized FS" popup; the udevadm trigger below enqueues the add
    # event that makes nickel re-detect it (no-op on slotless devices).
    if [ -e "/dev/mmcblk1p1" ]; then
        umount /mnt/sd 2>/dev/null
    fi

    # Relaunch the stock stack exactly like the reference implementation,
    # KOReader's platform/kobo/nickel.sh: hindenburg + nickel + udevadm
    # trigger, and NOTHING else. In particular do NOT relaunch sickel (the
    # FW watchdog): KOReader kills it on entry (koreader.sh) but never
    # restarts it, and that recipe is what ships to every KOReader user on
    # this hardware. Relaunching it ourselves was an unsourced deviation —
    # and a watchdog restarted outside init is a plausible culler of the
    # freshly started nickel (which would strand NickelMenu's failsafe).
    /usr/local/Kobo/hindenburg &
    LIBC_FATAL_STDERR_=1 /usr/local/Kobo/nickel -platform kobo -skipFontLoad &
    [ "${PLATFORM}" != "freescale" ] && udevadm trigger &

    return 0
}

# --- NickelMenu failsafe guard -------------------------------------------
# Never kill nickel while its failsafe has the library parked (see the
# NickelMenu protection notes at the top), and never walk away from a nickel
# we started while it is still parked.

# --- MTK: exit by reboot, never by restarting Nickel in place -------------
# On MTK Kobos (Libra Colour, Clara BW/Colour) the kernel panics when Nickel
# is restarted in place after the Bluetooth stack has been up since boot:
# Nickel re-inserts the WMT modules, which are not idempotent, and wmt_drv
# hits a NULL pointer in _osal_fifo_deinit (koreader/koreader#12739, Oops
# captured on monza). The panic lands ~1.7 s into Nickel's start, inside
# NickelHook's failsafe window, so libnm.so stays parked as
# libnm.so.failsafe and NickelMenu is gone after the reboot
# (pgaskin/NickelMenu#220, OGKevin/kobo.koplugin#213). Powering Bluetooth
# off over D-Bus or killing btservice/mtkbtd first does NOT prevent it
# (kobo.koplugin docs/dev/investigations/bluetooth/mtk/05-known-issues.md).
# kobo.koplugin and koreader#12739 also report the same panic from Wi-Fi
# state alone, and no reliable "Bluetooth was used" probe is documented
# (OGKevin: `pidof btservice` misses cases). So on MTK hardware gideon
# always returns to Nickel with a clean reboot. Nickel is not running
# during that reboot, so NickelMenu's failsafe is never armed. Other
# platforms keep the fast in-place restart.
is_mtk_platform() {
    case "${PLATFORM:-}" in mt*) return 0 ;; esac
    # The MTK WMT Wi-Fi control node (KOReader's nickel.sh powers MTK Wi-Fi
    # through it); present only on MTK Kobos.
    [ -e /dev/wmtWifi ]
}

i=0
while nm_failsafe_armed; do
    i=$((i + 1))
    [ "$i" -ge 100 ] && break # ~25 s upper bound; never hang the launch
    usleep 250000 2>/dev/null || sleep 1
done
# Still parked once the window is long past: nickel's disarm never came.
# NickelMenu is still loaded in this nickel (its code stays mapped), so put
# the file back now, while there is a chance — and drop any rescue copy a
# previous exit left behind (the window it guarded is over).
nm_failsafe_heal
nm_clear_rescue
nm_log launch

# Stop nickel and its watchdog/helper daemons so the screen is ours, and
# wait for nickel to actually exit (up to ~4s) instead of guessing — both
# processes fighting over the framebuffer stomps gideon's first paint.
killall -TERM nickel hindenburg sickel fickel 2>/dev/null
i=0
while pkill -0 nickel 2>/dev/null; do
    i=$((i + 1))
    [ "$i" -ge 16 ] && break
    usleep 250000 2>/dev/null || sleep 1
done

# Remove Nickel's hardware-status FIFO: with nickel gone, udev/udhcpc
# scripts can hang forever on open() against it (KOReader's koreader.sh
# does exactly this).
rm -f /tmp/nickel-hardware-status

# gideon turns the panel upright for itself and puts it back when it
# closes; remember Nickel's rotation here too, so a gideon that died
# without cleaning up (a crash, a kill) still hands Nickel a framebuffer it
# can draw on. Nickel restarted in place on a rotated panel comes up with
# every menu sideways or torn — a reboot used to hide this.
FB_ROTATE=/sys/class/graphics/fb0/rotate
NICKEL_ROTATE=$(cat "$FB_ROTATE" 2>/dev/null)

/mnt/onboard/.adds/gideon/bin/gideon browse --library /mnt/onboard/Manga \
    >>/mnt/onboard/.adds/gideon/browse.log 2>&1

if [ -n "$NICKEL_ROTATE" ] && [ "$(cat "$FB_ROTATE" 2>/dev/null)" != "$NICKEL_ROTATE" ]; then
    echo "$NICKEL_ROTATE" >"$FB_ROTATE" 2>/dev/null
fi

# The Bluetooth radio is deliberately NOT touched here: the rfkill
# soft-block that briefly lived at this spot (PR #121) crashed the Kobo on
# every exit and was reverted (PR #122). The exit-with-Bluetooth kernel
# panic is avoided below by rebooting instead of restarting Nickel.

# Recover the stock UI in place; flush writes first. If the failsafe
# tripped anyway (a race, or an older gideon killed nickel inside the
# window), put NickelMenu's library back before nickel comes up.
sync
nm_failsafe_heal
# MTK: restarting Nickel in place can panic the kernel inside NickelMenu's
# failsafe window (see the MTK section above). Reboot instead; Nickel comes
# up from a clean boot.
if is_mtk_platform; then
    echo "gideon-launch: MTK device; rebooting instead of restarting Nickel" \
        >>/mnt/onboard/.adds/gideon/browse.log 2>/dev/null
    nm_log exit-reboot-mtk
    sync
    sleep 1
    reboot
    exit 0
fi

# From here until nickel's failsafe disarms, a reboot would strand
# NickelMenu: stage its library for the next boot to reinstall.
nm_stage_rescue
nm_log exit
restart_nickel

# Fallback: if nickel didn't appear within ~10s, reboot — that reliably
# brings the stock UI back, exactly like the old behavior.
i=0
while ! pidof nickel >/dev/null 2>&1; do
    i=$((i + 1))
    if [ "$i" -ge 40 ]; then
        # Rebooting can also catch a half-started nickel inside its
        # failsafe window — restore the library first.
        nm_failsafe_heal
        sync
        sleep 1
        reboot
        exit 0
    fi
    usleep 250000 2>/dev/null || sleep 1
done

# Nickel is up — but NickelMenu's failsafe is armed again: the library was
# parked when nickel's plugin loader pulled libnm.so in, and only the
# disarm thread (fires 3 s after nh_init returns — see the guard comment
# above for the sourced details) puts it back. If nickel dies before that,
# the library stays parked and NickelMenu has "uninstalled itself" come
# the next boot, with nobody left to notice. So don't exit yet: babysit
# the window until the failsafe disarms, and restore the library ourselves
# if nickel dies first (or the disarm never comes within ~30 s).
#
# "Not parked" alone does not mean the window is over: nickel loads its
# plugins a moment after its process appears, so right after pidof
# succeeds the library may not have been parked YET. Clearing the rescue
# then would drop it just before the window it exists for. So keep watching
# until nickel is past the age at which the failsafe can still be armed
# (nm_failsafe_armed: parked, or nickel younger than 25 s).
i=0
while nm_window_open; do
    i=$((i + 1))
    if [ "$i" -ge 120 ]; then
        # Init hung with the failsafe still armed: keep NickelMenu alive
        # (a double restore is harmless — NM's own rename just no-ops).
        nm_failsafe_heal
        nm_log heal-after-hang
        break
    fi
    if ! pidof nickel >/dev/null 2>&1; then
        # Nickel died inside its window: restore the library, then reboot —
        # a clean boot reliably brings the stock UI back with NickelMenu
        # intact.
        nm_failsafe_heal
        nm_log nickel-died-in-window
        sync
        sleep 1
        reboot
        exit 0
    fi
    usleep 250000 2>/dev/null || sleep 1
done

# The window has passed with NickelMenu back in place: the rescue copy is
# no longer needed, and must not reinstall anything on a later boot.
nm_clear_rescue
nm_log disarmed
exit 0
