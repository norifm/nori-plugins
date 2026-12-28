# USB DAC equalizer

Plug in a compatible USB DAC, start playback and open **Equalizer**. The first card shows the EQ stored
on the DAC. Choose **In nori** for software EQ or **On** your DAC to leave nori’s EQ out of playback
on this output. A curve saved on the DAC travels with it to other apps and devices.

## Save a curve

1. Lower the volume. On Android, grant USB access when prompted or tap **Allow USB access** on the
   plugin page. Keep playing if the DAC needs an active stream to answer.
2. To choose a destination, open the plugin page and tap **Read settings**. If **Save EQ to** appears,
   choose a user bank and reopen **Equalizer**. Otherwise the plugin uses the current bank. Some
   devices require you to select an editable bank on the DAC first.
3. Preview the fit in **Equalizer**. Check the destination, bands and preamp before confirming.
   A save can overwrite the previous curve in that bank. Leave the DAC connected and avoid changing
   presets until nori has read the result back.

Some devices store changes immediately. An interrupted or unconfirmed save can leave part of the new
curve on the DAC. Read it again before retrying. After a restart, Android may ask for permission again.
Some cables start on a factory preset even after saving. Select Custom on the plugin page to hear the
saved curve. A separate EQ switch may also need to be turned on.

## Adjust hardware settings

Connect one compatible DAC and tap **Read settings**. The controls depend on the device, firmware and
USB mode. Change one value and tap **Apply change**. Editing another control discards the previous
unsent change. If the device restarts, read its settings again to check the result.

**Extra attenuation on save**, where available, is remembered locally per model. The cut is included
in the next EQ preview. The DAC reports only the combined preamp. Check the level before copying a
curve back and saving it again.

## Compatibility

The plugin uses the [Contour USB catalog](https://github.com/Chronosauros/contour/tree/2167349d6b2ec32566b8fa169fddbff45e9d0708/devices).
It runs on Android and in nori’s desktop and terminal apps with USB report support. Some alternate USB
modes are read-only. Windows lacks the input control reads required by some cables. On Linux, grant
access to the HID device with a [udev rule](https://github.com/norifm/nori/blob/master/docs/developers/plugin-host.md#let-a-linux-user-open-a-dac).
The Flatpak sandbox blocks access. The plugin works offline and uses USB only.

Tests use recorded reports and simulated hardware. Physical testing of this plugin is still pending.

## Credits

The device records, protocols and captures come from [Contour](https://github.com/Chronosauros/contour)
by Chronosaur. They include work from [devicePEQ](https://github.com/jeromeof/devicePEQ) and
[FreeDSP-Studio](https://github.com/EffectiveEquivalent/FreeDSP-Studio). See NOTICE for details.
This is an independent plugin, unaffiliated with Contour and the hardware manufacturers.
