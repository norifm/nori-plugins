# DLNA

Plays your music from nori on a UPnP/DLNA renderer on your network: a network receiver, a speaker or a
TV. The device fetches the audio from nori over Wi-Fi or Ethernet, with no AirPlay and no Bluetooth.

Open the **Playing on** sheet, and nori looks for renderers while the sheet is open. Choose one, and the
music plays there.

- The device plays nori's final audio, so the equalizer, AutoMix and gapless playback stay.
- The device holds a second or two of music before it plays, so a skip or a seek is heard after that long.
  A pause is heard at once. After a pause the device fetches the music anew: it comes back after a second
  or two, without what the device still held.
- With **Send the original file** on, the device fetches each song from your server itself, as the
  server keeps it, and nori only tells it what to play. The phone does almost no work, and a skip, a
  seek or a pause is heard at once. Songs follow each other without a gap where the device can, except
  shuffled or repeating one song. The equalizer and AutoMix don't apply, and the device must reach your
  server. A profile without such files (YouTube Music, local files) sends nori's audio.
- The volume keys set the device's own volume, by the step set in **Volume key step** (5% unless you
  change it). A volume set on the device itself shows in nori within a few seconds.
- If you leave the network or turn off the device, nori returns to the default output even when
  playback is paused. Switching inputs on the device also ends the cast during playback.
- The device must be on the same network as nori. On macOS, nori needs **Local Network** access in
  System Settings › Privacy & Security.
- The audio goes out as lossless WAV, so the device must play WAV. Tested with a Yamaha R-N602 from
  macOS; other devices are untested.

Made by Askamov. The code and its issues are at https://github.com/Askamov/nori-dlna.
