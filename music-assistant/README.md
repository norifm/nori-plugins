# Music Assistant

Browse your Music Assistant library, manage favorites and playlists, and listen on a speaker
or group connected to your server. On supported nori builds, Sendspin also plays on this device.

## Connect

1. Create a personal access token in your Music Assistant profile. The account needs access to
   the music sources and players you want to use.
2. Enable this plugin in nori. If your server uses a public address, allow the plugin to reach
   public hosts when installing it.
3. Add a Music Assistant profile. Enter the server address (for example, `http://musicassistant.local:8095`)
   and paste the token into **API key**. Use HTTPS outside your trusted home network.
4. Open the profile, choose a Music Assistant speaker in the output picker and play a song.

## Listen on this device

With [receiver support](https://github.com/norifm/nori/pull/874) in your native nori build,
choose this device in the output picker and start a song. Music Assistant sends audio directly
to nori through Sendspin. Use nori’s playback and queue controls. Volume stays local to this device.

A reverse proxy needs to forward WebSocket connections for both `/ws` and `/sendspin` under the
server address you entered. For HTTPS, use a certificate trusted by the receiver. Profile
proxies and offline downloads are unavailable for local playback.

## Other speakers

Open the output picker and choose a Music Assistant player. Starting playback replaces that
player’s queue. Choose this device again to disconnect. If a speaker is missing, check its
availability and your account’s permissions in Music Assistant. For a grouped speaker, choose the group.

On these speakers, nori sends one track at a time. There can be a pause of several seconds
between tracks while Music Assistant confirms the previous track ended. For a track with no
known duration, keep the player visible so nori can detect when it ends.

## Library changes

Favorites and playlist changes go to Music Assistant. They require library write access, and
renaming a playlist can require library management access. Music Assistant processes changes
to playlist tracks in the background. Reopen the playlist if the change hasn't appeared yet.

## Credits

Music Assistant integration by [AnnikenYT](https://github.com/AnnikenYT).
