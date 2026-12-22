# USB DAC equalizer

Some USB DACs store an equalizer of their own. It plays whatever they are plugged into, on top of nori's
unless you turn one off. With this plugin, nori shows that equalizer first in **Equalizer** while the DAC
plays, and can run its own on the DAC.

It works on Android, and in the desktop app and the terminal app.

## What you can do

- See what the DAC holds: its bands, pre-amp and active slot. nori tells you when you hear both equalizers.
- Copy the DAC's curve into nori, on Android.
- Choose **In nori** or **On** your DAC. On the DAC, nori turns its own equalizer off for that output, so
  bit-perfect playback and offload stay available. nori remembers the choice for each output.
- On a FiiO KA15, fit nori's curve to the DAC and save it to USER1. nori shows how close the fit is, asks you
  to confirm, and reads the DAC back before it says **Saved**.

nori reads the DAC when it starts playing and when you open the equalizer. It writes only after you confirm.

## Supported DACs

nori reads all of these. It saves only to the KA15's USER1.

- FiiO KA15, FiiO JadeAudio JA11 and FiiO K13 R2R
- CrinEar Protocol Micro and Protocol Max
- TRN Black Pearl and TANCHJIM SPACE II
- Moondrop Echo-A and AFUL EMBER-01

## Good to know

- To save to a KA15, select USER1 on it first. nori reads its other slots and never writes to them.
- While nori saves, leave the DAC connected and don't switch its presets.
- With two DACs of the same model attached, nori can't tell which one plays, so it reads neither.
- On Android, nori asks for USB access when you install the plugin or tap **Allow USB access**.
- On Linux, your user needs access to the DAC's HID device. See
  [the udev rule](https://github.com/norifm/nori/blob/master/docs/developers/plugin-host.md#let-a-linux-user-open-a-dac).
  The vendor ID is `2972` for FiiO and `3302` for the others. nori's Flatpak can't reach it.
- The plugin sends nothing to the internet.

The reports match captures of DACs that worked. The plugin itself hasn't been tried on a real DAC yet.

## Credits

The protocols, device details and captures come from
[Contour](https://github.com/Chronosauros/contour) by Chronosaur (Apache-2.0). Its WalkPlay protocol comes
from [devicePEQ](https://github.com/jeromeof/devicePEQ) by Jerome O'Flaherty (0BSD). The package's `NOTICE`
says what was taken and changed.

This plugin is unofficial. The makers of these DACs and Contour neither endorse it nor have anything to do
with it.
