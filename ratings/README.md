# Ratings

Ratings adds a five-star scale to the song and album menus on a Subsonic server (such as Navidrome), and
shows a song's rating in its Details sheet.

- Tap a star to rate from 1 to 5.
- Tap the current star again to clear the rating.
- Ratings are saved directly on your server with Subsonic's `setRating` endpoint, and update smart playlists
  such as Top rated right away.

Only shown for songs and albums on a Subsonic account; local files, external provider items, and other
sources are left untouched.
