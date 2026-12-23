# Looker privacy policy

*Last updated: 24 December 2026*

Looker is a file explorer and file viewer for Windows. It contains no analytics, telemetry, advertising or tracking,
and it has no accounts. The only thing it does online by itself is check for updates.

## What stays on your PC

- **Your files.** Looker opens the files and folders you choose and never uploads them anywhere.
- **What Looker remembers.** Your settings, recent files and folders, bookmarks, colour labels and favourites, the
  place you reached in a video, and unsaved text from the editor are kept in Looker's own app data folder.
- **The search index.** Looker keeps a list of the names of the files and folders on your PC's drives, so it can
  search them quickly. It never leaves your PC. Turning off Search index in Settings deletes it.

Settings > Reset Looker puts your settings back to their defaults and clears recent files and bookmarks. Uninstalling
Looker removes its whole app data folder.

## Network use

- **Updates.** The Microsoft Store version asks the Microsoft Store through Windows, which Microsoft's
  [privacy statement](https://privacy.microsoft.com/privacystatement) covers. The GitHub version downloads a small
  file from Looker's GitHub releases page that names the latest version, and the update itself when there is one.
  GitHub sees your IP address, as any website does, and its
  [privacy statement](https://docs.github.com/site-policy/privacy-policies/github-general-privacy-statement) covers
  that. Looker adds nothing about you or your files to either request.
- **Showing a photo on a map.** If you choose to see where a photo was taken, Looker opens Google Maps in your browser
  with the photo's coordinates in the address. It only does this when you click it.
- **Links.** Other links you click, such as Looker's website, open in your browser or mail app.

Files in cloud folders (such as OneDrive) may be downloaded by Windows when you open them. Windows and your cloud
provider handle that, not Looker.

## Older versions with a Looker Pro key

Looker Pro was a paid upgrade until its features became free for everyone. The current version doesn't use a key and
never contacts the licence server.

Looker 3.1.310 and earlier still check a Looker Pro key if you entered one. They send the licence server at veil.page
the key, a one-way code made from the PC's Windows ID, another made from its hardware IDs, and the Windows version,
processor type and Looker version. This happens when the key is activated, about once a week after that, and when it's
deactivated. The server keeps the licence and any email address it was issued to, those details for each PC, when each
PC last checked in, and a one-way code of the network the request came from. It never receives your files, your folder
names or what you do in Looker. Updating Looker stops these checks.

To have a licence and its details deleted, write to hello@veil.page.

## Contact

If you have a question about this policy, open an issue at
[github.com/fayewave/Looker](https://github.com/fayewave/Looker/issues) or write to hello@veil.page.
