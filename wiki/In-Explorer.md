**Settings > Creel in Explorer's right-click and right-drag menus** adds two menus:

- **Right-click** files, folders or archives: open, extract, compress.
- **Drag with the right button** and let go over a folder: *Extract files...*, *Extract here*, *Extract to "name\\"*, *Add to archive...*, *Add to "name.7z"* and *Add to "name.zip"*. Everything ends up in the folder you dropped on, network shares included.

![Explorer's menu after dragging with the right button](https://raw.githubusercontent.com/MikeLBN/creel/main/docs/drag-menu.png)

**Settings > Creel under "Open with"** lists Creel for archives. Windows only lets you pick the default program yourself, so Creel opens that page for you.

Both switches write to your user's part of the registry only, and take everything out again when turned off. The menu after dragging needs the small file `CreelMenu.dll`, which Creel puts next to itself. Explorer may hold on to it for a while. To delete Creel, turn both switches off first. If the file can't be deleted yet, sign out and in.

On Windows 11 the right-click menu is under **Show more options**.
