# Customizable Discord Rich Presence Plugin

Needs nori 1.3.5 or later, on the desktop. Android is not supported: this plugin is desktop only.

Turn on **Auto share songs** to put a two-hour public link to each song on your Discord profile.
This also lets Discord load cover art from your server. Navidrome needs `EnableSharing` enabled.
With sharing off, Discord can still show artwork that is already public.

Turn on **Show album covers** to use public artwork from your Subsonic server without sharing
playable songs. This is off by default. Your server must return a public HTTPS image URL from
`getAlbumInfo2`. Anyone with the URL can view the artwork, and it may reveal your server address.
