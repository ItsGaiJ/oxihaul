Oxihaul, portable version
=========================

A download manager. Start oxihaul.exe. Its icon appears in the notification
area, and closing the window doesn't stop downloads: choose Quit in the menu
for that.

If Windows says "Windows protected your PC", click More info, then Run anyway.

Where things go
---------------
The settings and the list of downloads stay in the folder "data", next to the
programs. To move Oxihaul to another place, quit it and move the whole folder.
Keep the file portable.txt: without it, Oxihaul uses the usual folder of an
installed copy, %APPDATA%\Oxihaul.

Outside this folder, Oxihaul only sets in Windows, for your account, where
Firefox finds it, its name for notifications and, if you turn it on, that it
starts at login. The last copy of Oxihaul that you started is the one that
Firefox uses.

Removing it
-----------
Quit Oxihaul, run this in a terminal in this folder, then delete the folder:

  .\oxihaul --unregister

Files you downloaded stay where they are.

Licences
--------
Oxihaul: LICENSE.txt (GNU General Public License, version 3 or later).
What it is built from: THIRD-PARTY-LICENSES.html.
Source and help: https://github.com/ItsGaiJ/oxihaul
