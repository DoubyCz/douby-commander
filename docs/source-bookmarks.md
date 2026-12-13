# Source bookmarks

The bar above each panel shows your own **source bookmarks** first, then the drives Douby
Commander finds by itself. They work like the bookmarks of a web browser: a bookmark leads
to a source, and holds other bookmarks nested to any depth.

They are defined by hand in `~/.config/doubycmd/source-bookmarks.toml`. Saving the file
takes effect at once, without a restart. There is no settings dialog for them yet.

## A bookmark

```toml
[[bookmark]]
name = "Home"
path = "~"
```

| Key | Meaning |
|---|---|
| `name` | The text on the button (required). |
| `path` | Where a click leads: a directory, or a URI (below). Without it the bookmark is only a folder of other bookmarks. |
| `icon` | An icon name of your icon theme (`folder-documents`, `drive-harddisk`, ...) instead of the default one. |
| `unavailable` | Your own words when the source cannot be opened, shown above the reason. The bookmarks in it say the same unless they have their own. |

A path may use `~` and `$VARIABLES`; a relative path is relative to your home directory.

## Nesting

Bookmarks in a bookmark are written with one more `.bookmark` for each level. On the bar
the bookmark gets an arrow and a click opens a menu of the bookmarks in it. When it has a
`path` of its own, that one is the first item of the menu, "All", above a line. Deeper
menus open beside it.

```toml
[[bookmark]]
name = "Server"
path = "/mnt/server"
unavailable = "The server is probably off."

[[bookmark.bookmark]]
name = "Projects"
path = "/mnt/server/projects"

[[bookmark.bookmark]]
name = "Disks"                 # only a folder, no path

[[bookmark.bookmark.bookmark]]
name = "Backup"
path = "/mnt/backup"
icon = "drive-harddisk"
```

TOML reads `[[bookmark.bookmark]]` as a bookmark in the last `[[bookmark]]` above it, so
the order of the sections matters.

## The path line

A directory under a bookmark shows by the bookmark's names in the path line above the
panel, the names separated by `>` and the real directories under them by `/`:
`Server > Disks > Backup/2026`. The bookmark leading the deepest into the directory wins;
if two lead to the same place, the one nearer the bar wins. The real path is in the
tooltip and in the editing of the path (double click).

## Network sources

A `path` with a URI (`sftp://host/dir`, `smb://server/share`, `dav://...`) is mounted
through the virtual file systems of the desktop (GIO) when clicked, asking for a password
if needed.

```toml
[[bookmark]]
name = "Laptop"
path = "sftp://laptop.local/home/user"
```

Opening a source that does not answer (a computer that is off) shows a loader over the
panel; after 10 seconds it gives up, with your `unavailable` text and the reason, and a
button to try again.

## Encrypted folders (gocryptfs)

A bookmark can unlock an encrypted folder of [gocryptfs](https://nuetzlich.net/gocryptfs/)
before it shows it. Instead of `path` it has a `connect` table:

```toml
[[bookmark]]
name = "Safe"
unavailable = "The server with the safe is not reachable."

[bookmark.connect]
type = "gocryptfs"
cipher_dir = "/mnt/server/safe"            # the encrypted directory, with gocryptfs.conf
mountpoint = "~/safe"                      # where it is unlocked to, made when missing
keyfile = "~/.config/gocryptfs/safe.key"   # optional
```

- Its default icon is a padlock.
- Without `keyfile` Douby Commander asks for the password in a window each time, and
  again after a wrong one. It is not stored anywhere.
- A click on a folder unlocked already just shows it. A dead unlocking left behind (the
  gocryptfs program killed, the network below it gone) is unmounted and unlocked again.
- The encrypted directory is checked with a time limit first: when it lies on a network
  mount that does not answer, you get your `unavailable` text instead of a hanging panel.
- The path line names the unlocked folder by the bookmark (`Safe/notes`), as any other.
- When `gocryptfs` is not installed, it is offered on the strip at the bottom of the
  window, installed by the package manager of your distribution.

## Drives found by the program

A bookmark leading exactly to a drive's mount point takes its place: the drive is left out
of the bar. Other drives are left out by `hide`, at the top of the file (before any
`[[bookmark]]`):

```toml
hide = ["/boot", "/boot/*", "/var/lib/docker/*", "log"]
```

- With `/` at the start it is a mount point, otherwise the name on the button.
- `*` stands for any characters (`/` too), `?` for one character.

Hidden drives stay in the drive menu of the panel's header.

## Mistakes in the file

A file that cannot be read (a typo in a key, a missing `name`) shows a warning sign in the
bar instead of the bookmarks; its tooltip and a click tell the reason. The drives are
shown as usual.

## From older versions

Versions 0.0.25 to 0.0.30 kept "places" in `~/.config/doubycmd/places.toml`, two levels
deep. When `source-bookmarks.toml` is missing, Douby Commander converts `places.toml` into
it once (the comments of the old file are not carried over) and from then on reads only
the new file. The old file stays as it was, for older versions on other computers.
