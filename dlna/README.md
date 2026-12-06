# DLNA

Plays your music from nori on a UPnP/DLNA renderer on your network: a network receiver, a speaker or a
TV. The device fetches the audio from nori over Wi-Fi or Ethernet, with no AirPlay and no Bluetooth.

Open the **Playing on** sheet, and nori looks for renderers while the sheet is open. Choose one, and the
music plays there.

- The device plays nori's final audio, so the equalizer, AutoMix and gapless playback stay.
- The device holds a second or two of music before it plays, so a skip or a seek is heard after that long.
  A pause is heard at once. After a pause the device fetches the music anew: it comes back after a second
  or two, without what the device still held.
- The volume keys set the device's own volume.
- The cast ends when the device is switched to another input or turned off.
- The device must be on the same network as nori. On macOS, nori needs **Local Network** access in
  System Settings › Privacy & Security.
- The audio goes out as lossless WAV. The renderer must support the stream. Tested on macOS with a Yamaha R-N602; other devices are untested.

Made by Askamov. The code and its issues are at https://github.com/Askamov/nori-dlna.
