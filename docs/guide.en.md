# Boxfish guide

[Русский](guide.md) · English

- [Installing on Windows](#installing-on-windows)
- [First connection](#first-connection)
- [Keys](#keys)
- [Terminal and tabs](#terminal-and-tabs)
- [Files](#files)
- [Snippets](#snippets)
- [Tunnels](#tunnels)
- [Agents](#agents)
- [Settings](#settings)
- [Shortcuts](#shortcuts)
- [If something does not work](#if-something-does-not-work)

Where to download the program is in the [README](../README.md#download), how to build it yourself in [Build and run](../README.md#build-and-run).

The shortcuts in the text are for Windows. On a Mac it is usually `Cmd` instead of `Ctrl`; the full list is in [On a Mac](#on-a-mac).

## Installing on Windows

Download `Boxfish-Setup-<version>.exe` from the [releases page](https://github.com/uitlaber/boxfish/releases/latest), or [build it](../README.md#build-and-run), and run it. No administrator rights are needed: the program is installed for you alone, into `%LOCALAPPDATA%\Programs\Boxfish`, and appears in the Start menu; a desktop icon is optional. It needs 64-bit Windows 10 version 1703 or newer. The licences, `LICENSE` and `THIRD-PARTY-LICENSES.txt`, lie beside the program.

The installer is not signed, so SmartScreen may say “Windows protected your PC”. If you downloaded the file from the releases page of Boxfish or built it yourself, click “More info” → “Run anyway”.

**Updating.** Run the installer of the new version: it installs over the old one. If Boxfish is running, also when hidden by the clock, or agents are connected to it, the installer says so and asks what to do. It is better to quit Boxfish yourself from the menu of its icon: forcing it to close breaks off open terminals and tunnels. In silent mode (`/VERYSILENT`) nothing is changed while Boxfish runs, and the exit code is not zero.

**Removing.** Settings → Apps → Boxfish. The program and the shortcuts are removed; your hosts, settings, keys and saved passwords stay, in the folder `%APPDATA%\Boxfish` and in the Windows Credential Manager.

If an agent was connected to `boxfish.exe` in another folder, connect it again: its settings hold the path.

## First connection

1. On the Hosts page click “Add”. The settings of the host open on the right.
2. Fill in the address, port and user.
3. Choose how to log in:
   - **Key.** In “Key” choose what to sign in with: [a key Boxfish keeps](#keys), “Keys from ~/.ssh” or “File on disk…” (a field for the path appears). If the key has a passphrase, you can type it into “Key passphrase” right away: it is kept in the Windows Credential Manager, on a Mac in the keychain. OpenSSH, `.ppk` and PEM keys are taken, also PEM encrypted with AES or 3DES.
   - **Password.** It is kept in the Windows Credential Manager (on a Mac in the keychain), not in the files of Boxfish.
4. Click “Connect”.

On a Mac the system sometimes asks whether Boxfish may take the password from the keychain, for instance after an update. The window of Boxfish keeps working meanwhile, the tab says “The Mac is waiting for an answer to its keychain” and connects by itself once you answer. If you deny it, you can type the password.

On the first connection Boxfish shows the fingerprint of the server key. Compare it with the one shown on the server itself and click “Trust and connect”. You will not be asked again until the key changes.

![The question about the key of a new server](images/en/new-server-key.png)

If a password, a key passphrase or a confirmation code is needed, Boxfish asks for it in the same window. Tick “Remember” if you do not want to type the password every time.

**Take hosts from `~/.ssh/config`.** The button is next to “Add”. The address, port, user and key file are taken. `Match` blocks and `ProxyJump` are ignored.

**Connect without saving a host.** Click `+` or press `Ctrl+K`, type `user@address:port` and press Enter. You can also find a saved host by name there.

**Connect through another server.** If a host can only be reached through a server in between, add that server to Boxfish first. Then choose it in “Connect through” in the settings of the host. Its own settings are used to log in to it, and the key of each server is checked separately. The terminal, files, tunnels and agents all go this way. The chain can be longer: the server in between can have its own “Connect through”. If you delete the server in between, the host will not connect directly but will ask you to choose another way.

**Long names.** When the name of a host does not fit in the list, its beginning and end stay, and the address is shortened first. Point at the name to see it in full.

**Environment.** Mark important servers as “Production”. Boxfish shows them in red and asks again before running snippets, and an agent cannot do anything there without your permission: for one action or [for a while](#permission-for-a-while).

## Keys

On the Keys page Boxfish keeps its own copies of private keys. One key serves many hosts, and its passphrase is typed once.

**Add.** The “Add” button:

- **From a file…** Choose a private key file. Boxfish does not change the file and no longer needs it for signing in. Do not delete it though: it is your backup (see “Save a copy” below).
- **Paste text…** Paste the whole key, from the `-----BEGIN` line to `-----END`.
- **Make a new one…** Ed25519 suits almost every server. RSA 4096 is for old servers that do not understand Ed25519. A passphrase is optional.

The name comes from the comment of the key or the name of the file and can be changed. If the same key is already kept, Boxfish opens it and says so. Once the dialog is closed, the private key is not shown on the screen again.

**The card of a key.** Rename the key, save, replace or delete its passphrase, copy the public key, see the fingerprint and the hosts that sign in with it. The “…” menu: “Save to a file…” and “Delete”. Before deleting, Boxfish names the hosts that will stop signing in; the public key stays on the servers.

**Install on a host…** Boxfish connects to the chosen host the way the host signs in now (asking for a password if needed; a production server is confirmed first), appends the public key to `~/.ssh/authorized_keys` and checks the sign-in with a new connection using this key alone. The keys already on the server stay. If the sign-in was checked, the button “Use this key to sign in” appears. Until you press it, the settings of the host do not change. The server needs a POSIX shell.

**A key for a host** can also be chosen in the settings of the host, in “Key”. The passphrase there is that of the key itself, shared by every host that uses it.

**Save a copy.** The copy in Boxfish opens only for this Windows user (on a Mac only with the keychain of this Mac). It is lost when the system is reinstalled, so save the key to a file and keep it somewhere safe. A key file without a passphrase is not protected: whoever gets it can sign in.

The keys lie encrypted in the data folder of Boxfish, in `keys/`. Agents do not see them: neither their names nor the keys.

## Terminal and tabs

- `Ctrl+Shift+C` copies the selected text, `Ctrl+Shift+V` pastes.
- The right mouse button copies if something is selected and pastes otherwise. It can open a menu instead: Settings → Terminal.
- A double click selects a word, a triple click a line. With `Alt` held down you select a rectangle.
- `Ctrl` + click opens a link, on a Mac `Cmd` + click.
- `Ctrl+Shift+F` searches the output.

Tabs of one host use one connection, so the second one opens without logging in again. If the connection is lost, Boxfish reconnects by itself: first after 2 seconds, then less and less often, but at least once a minute. The previous output stays on the screen, and commands are never repeated by themselves. “Do not reconnect” stops the attempts, “Reconnect now” hurries them. When a password is needed or the server refuses the login, the attempts stop and you decide. After your own `exit` Boxfish does not reconnect. For hosts with command blocks the new shell opens in the same folder, for the others in the home folder.

**Ask an agent.** Select output you do not understand, and “Copy” and “Ask an agent” appear next to it. The second button shows the text the agent will see and a field for your question. “Open in Claude Code” opens a new Claude Code window with this question, and the arrow next to it lets you choose Codex. Boxfish does not add the name or address of the host.

Boxfish tries to find passwords, tokens and keys and replaces them with the word “hidden” on a yellow background. The agent gets exactly the text you see. If too much was hidden, click “Show as is”. Boxfish may not recognise an unusual password, so look at the text before sending it.

To ask in a chat that is already open, use “Copy” and paste. On a Mac “Open in …” opens a new window of the Terminal app. The question gets there through a temporary file that only you can read; it is deleted before the agent starts. The agent starts in an empty folder and may first ask whether you trust it.

**Command blocks.** They are turned on for each host separately: the “Command blocks” switch at the bottom of the host settings, from the next connection on. A bar appears to the left of each command: green if all went well, red if there was an error. On the right you see how long the command ran. A failed command has “Copy” (the command and its output) and “Retry”: the command is pasted into the terminal, and you press Enter.

Boxfish creates no files on the server. It works with bash; with other shells the terminal stays as usual. The “Last login” line is not shown when logging in with blocks. If the terminal closes at once after you turn this on, the server does not accept such a start: turn the switch off.

**When a long command ends.** If it ran for more than 30 seconds and the Boxfish window is not in front, you get a notification: on which host, with what result and how long it took. Click it to open the right tab. The notification has only the name of the program, without its parameters, because those may contain passwords. It works for hosts with command blocks and is turned off in Settings → Terminal.

**Server status.** Below the terminal you see how busy the processor, memory and disk are. From 90 % the number turns red; point at it for details and all disks. Boxfish reads these numbers every 5 seconds through the same connection and installs nothing on the server. It works on Linux servers and is turned off in Settings → Terminal.

### Quick search

`Ctrl+K` (`Ctrl+Shift+K` in the terminal) opens one search line for everything. While it is empty, only hosts are listed. Start typing to find more:

- **Snippets** of this host and shared ones, if a terminal is open. The command is only pasted; you press Enter in the terminal.
- **Tunnels.** Enter turns a tunnel on, or off if it is running.
- **Actions:** commands with their shortcuts, pages and sections of the settings.

You can type several words in any order. `user@address:port` connects without saving a host.

### Several terminals on one screen

A tab can be split: up to two terminals across and up to two down.

1. Click one of the two buttons at the top right, or press `Ctrl+Shift+D` (a terminal on the right) or `Ctrl+Shift+E` (a terminal below).
2. Choose a host. The same one is already chosen: Enter opens another terminal of it.

- The active terminal has a frame. Click another one or press `Ctrl+Alt+arrow` to move to it.
- The borders between terminals can be dragged.
- “Files”, “Snippets” and the search belong to the active terminal.
- `Ctrl+Shift+W` closes the active terminal; the cross on the tab closes all terminals of the tab. If a shell is running, Boxfish asks first.

## Files

Click “Files” at the top right of a host tab.

![The file panel](images/en/files.png)

- **Go to another folder:** click a part of the path above the list; `/` leads to the root of the server. Above the path are the buttons “Back”, “One folder up” and “Home folder”. Click to the right of the path to type one. To go into a folder from the list, use “Go to the folder” in the right-click menu.
- **Favorite folders:** the star at the end of the path line adds the open folder to the favorites, and a second click takes it off; it is filled for a favorite folder. The arrow beside it opens the list. A search by name and path is at the top, with the cursor already in it. A row shows the name and, muted, the folder it lies in; a long path is shortened and shown whole on hover. A click on a row opens the folder; “Back” returns. The cross removes a folder without going into it (which helps when it has already been deleted), and the list stays open. From the keyboard: the arrows choose a row, Enter opens it, Esc closes the list. Any folder of the file list can be added or removed from the right-click menu. Nothing leaves the favorites by itself. Each server has its own list, kept with the host and carried into its copy; the files of this computer have a separate one. Agents do not see it. If you delete a host from the list while its tab is open, there is nowhere to keep favorites.
- **Sort:** click the header “Name”, “Changed” or “Size”; a second click reverses the order. Folders are always on top. Boxfish remembers the choice for all servers. A narrow panel has room for only one column, so the date appears once you widen the panel.
- **Upload to the server:** drag files or folders from Explorer (Finder on a Mac) or choose “Upload here…” in the right-click menu.
- **Download:** “Download…” in the same menu.
- **Edit a file:** open it with a double click or Enter and save with `Ctrl+S`. The editor opens UTF-8 text up to 5 MB.
- **Edit in your own editor:** “Open in …” in the menu. Saving in that editor does not change the file on the server: a line with an arrow button, “Send”, appears at the bottom of the panel, and the file goes only when you click it. Boxfish first shows which lines will be added and which will go. One file can be open in two editors: each has its own copy and its own button; point at the line to see which editor it is. If you send both, Boxfish asks before the second one what to keep. Choose the editor with “Another editor…” or in Settings → Files.
- **Bring back a previous file:** “Previous versions…” in the menu of a file. Before each save from the Boxfish editor and each sending from an external editor, what was in the file stays on this computer. Choose a version by its time. “View” opens it read-only: “Changes” shows the difference from what is on the server now (“+” is in this version, “−” only in the current file), “Whole file” shows the whole text, which you can select. “Copy” takes the whole version; it is unavailable for binary files and files that are not UTF-8. A very large file is shown only in part. To bring a version back, click “Restore…” and look at what will change. The current file goes to the list as well, so you can undo the restore.
- **Follow a log:** “Follow the log” in the right-click menu. The file is not downloaded: Boxfish reads its end, up to the last 10,000 lines, and then once a second whatever was added. Lines with errors are red, with warnings yellow. The search field and “Errors only” look through the loaded lines, not the whole file. Scroll up and the lines stand still; the “New lines” button takes you back down. You can copy the selection or send it with “Ask an agent”.
- **Change permissions:** “Permissions…” in the right-click menu. Tick who may read, change and run the file, or type a number such as `755`. For a folder only its own permissions change, not those of its contents. The owner and group are only shown.
- **Go to a folder in the terminal:** “Open in the terminal”.

If the file on the server changed while you were editing it, Boxfish does not silently overwrite it but asks what to do. What you replace stays in “Previous versions”.

### Computer and server files side by side

In Files, click the monitor icon labelled “Show files on this Mac” or “Show files on this computer”. Your home folder opens on the left in place of the terminal. The server stays on the right. Drag the divider to resize the panels. Click “Terminal” to bring the terminal back beside the server, or click “Files” again to close both panels. Each panel remembers its folder and selection. Transfers continue in the background. Opening a server file in the editor closes the computer panel; the same monitor icon brings it back.

Select files or folders and drag them onto a folder in the other panel. To copy to its current folder, drop on empty space, press `F6`, or right-click and choose “Send to server”, “Download to Mac” or “Download to this computer”. Press `Tab` to switch panels. If a name is taken, you can replace the file, keep both, skip it or cancel. Before merging folders, Boxfish asks about each conflict in turn, including those in subfolders. “Do the same for the rest” applies your choice to those too. Cancelling at this stage leaves everything unchanged. Each selected folder gets one transfer line. Click the cross on the transfer line to stop copying.

Right-click a file or folder in the left panel to copy its path or show it in Finder or Explorer. Double-clicking a local file does not launch it.

- To create an empty file or a folder, choose “New file” or “New folder” in the menu or above the list, type the name, and press `Enter`. Boxfish never overwrites a taken name. To rename a file or folder, press `F2`. Type the name in the row and press `Enter`. You can change just the capitalization. If the name is taken, both items keep their original names.
- On Mac, “Permissions…” changes permissions only for the selected item. The contents of a folder keep their permissions.
- “Delete…” or `Delete` (also `⌘Backspace` on Mac) asks for confirmation. On this computer, Boxfish moves items to the Trash or Windows Recycle Bin, where you can restore them. If the bin is unavailable, the item stays in place. Removing a link leaves its target intact. You cannot rename or delete a drive root, your home folder or its parents.

In the right panel, “Delete…” removes items from the server permanently. Check the location before confirming.

To switch drives, click “Drives” next to “Home folder” or press `Alt+D` (`⌥D` on Mac), select a drive with the arrow keys and press `Enter`. A check mark shows the current drive. “Back” returns to the previous folder. On Windows, you can also go up from the root to see all drives. If a folder is unavailable, check permissions or reconnect the drive and click “Retry”.

## Snippets

A snippet is a saved command. You can add one on the Snippets page, in the settings of a host or in the “Snippets” panel of a tab.

![Snippets next to the terminal](images/en/snippets.png)

- A click on a snippet pastes the command into the terminal; you run it yourself.
- The ▷ button runs it at once. On a production server Boxfish asks first, and on a Mac it can also [check that it is you](#confirm-that-it-is-you).
- “Show on all hosts” makes a snippet shared.

### Variables

A command can leave places that Boxfish asks about before running it: `{{name}}` or `{{name:default value}}`. For example, `docker logs --tail {{lines:200}} {{container}}`.

- A name starts with a letter, then letters, digits, `_` and `-`. Other braces stay as they are: `${VAR}`, `{a,b}`, `{print $1}`, `{{.Names}}`, `{{json .}}`, `{{ x }}`. In a command with a docker template (`{{range …}}`, `{{if …}}`) its `{{end}}` and `{{else}}` are not variables either.
- A click on such a snippet, or ▷, opens fields right in the panel, and the terminal stays in sight. The “Result” line shows the finished command. Enter does what you asked for: after a click it pastes, after ▷ it runs. Esc closes the fields.
- While any field is empty the buttons do nothing.
- Values go in as they are, **without quotes**: the shell reads a space, `;` or `$` in a value its own way. If you need quotes, put them in the command: `grep '{{text}}' app.log`. A value cannot have line breaks or control characters.
- What you typed is remembered while the tab is open, in memory only: it is not written to disk or to logs. The finished command goes where any typed one goes, for example into the shell history of the server.
- From Ctrl+K (Cmd+K on a Mac) such a snippet opens the same fields in the panel.

## Docker

Click “Docker” at the top right of a host tab. A list of containers opens on the right, grouped by Docker Compose project: state, processor, memory and image. It refreshes about every 5 seconds while you can see it. While the window is hidden, minimized or fully covered by other windows, Boxfish does not ask the server, and it refreshes the list at once when you come back. (On Windows a covered window counts as visible.) The exception is an open log of a stopped container: then the list is still asked for, so no lines are missed after a restart. Boxfish installs nothing on the server; it only runs the `docker` command over the same connection.

- **Logs:** click a container and its log takes the place of the terminal: the last 500 lines and whatever is written after. The time on the left is Docker’s time on your computer’s clock. Scroll up and the lines stand still; the “New lines” button takes you back down. `Ctrl+Shift+F` searches the log, and you can copy the selection or send it with “Ask an agent”. The cross brings the terminal back.
- **A terminal inside a container:** the “Terminal” button above the log of a running container opens it in a new tab, and the arrow beside it lets you choose: “Open in a tab”, “Open on the right” or “Open below”. It is an ordinary terminal: a grid of up to 2×2, search, copying, snippets. Boxfish runs `docker exec -it` over the same connection, with no second sign-in: bash, or sh when the container has no bash. On a production server it asks first and shows the exact command, and on a Mac it can also [check that it is you](#confirm-that-it-is-you). When you split a terminal, the list has the running containers of this server besides the hosts (from the list the Docker pane has already loaded).
  - When the container stops, the shell exits or the connection is lost, the text stays and “Open again” appears. Boxfish finds the container of the same name, even if it was recreated, and says so. It never goes back into a container by itself. If no other host tabs are open and the server needs a password, entering it once is enough: the connection stays open while the entry or owner confirmation question is open. After cancellation or refusal it closes unless other tabs hold it open. After a connection loss, the owner must confirm entry again.
  - If there is no way in (the image has no shell, as distroless ones, you have no rights to Docker, or the container is gone), Boxfish says why.
  - When the bar above the log is short of room (a narrow window or a tile of the grid), the “Terminal”, “Restart”, “Stop” and “Start” words give way to icons with tooltips.
  - Such a tab has no “Files”: they would be the files of the server, not of the container. “Docker” and “Snippets” belong to the server, and a snippet goes into the terminal of the container. The load of the server, command blocks and notices about long commands are off here.
  - Agents do not read these terminals.
  - Boxfish asks before closing such a tab. Docker may leave what runs in the container running.
- **Actions:** “Restart”, “Stop” and “Start” above the log. Stop and restart always ask first, and on a production server start does too; the question shows the exact command. On a Mac Boxfish can also [check that it is you](#confirm-that-it-is-you).
- **If there is no list:** Boxfish says why. Most often the user has no rights to Docker: add them to the `docker` group and connect again. Mind that this group gives the same rights as root. Boxfish never asks for a `sudo` password and never runs `sudo`.

An [agent](#docker-and-the-state-of-a-server) can do all of this too.

## Tunnels

A tunnel opens a port of the server on your computer. For example, to connect to a database that can only be reached from the server itself:

1. Open Tunnels → “Add”.
2. Choose the server in “Through host”.
3. “Port on this computer”: `5433`. “Address on the server”: `localhost`. “Port on the server”: `5432`.
4. Click “Add” and turn the switch on.

Now a program on your computer can connect to `localhost:5433`. Other computers cannot use this port. The tunnel works while Boxfish is running: the [close button](#closing-the-window-on-windows) only hides the window, and the tunnel stays on.

![A running tunnel](images/en/tunnels.png)

With “Turn on when connecting to the host” the tunnel turns on by itself.

## Agents

An agent (Claude Code, Codex or another program with MCP) can run commands and work with files on your servers through Boxfish. It gets no passwords, keys or paths to keys.

### Connecting

1. Open Agents → “Connect” and copy the command for your agent.
2. Run it in an ordinary terminal of your computer and restart the agent. The command for Claude Code adds Boxfish for all your projects (`--scope user`). If you added Boxfish without it before, it is only seen from the folder where the command was run: run the new one.
3. Change “Agent access” in the settings of the host you need. At first it is “None”.
4. Keep Boxfish open while the agent works.

For other programs the same window has ready settings to copy. For JSON they are:

```json
{
  "mcpServers": {
    "boxfish": {
      "command": "C:\\Programs\\boxfish.exe",
      "args": ["mcp"]
    }
  }
}
```

To check, ask the agent: “show my hosts in Boxfish”.

### Access to a host

| Value | What it means |
| --- | --- |
| None | The agent does not see this host |
| Ask | You have to allow each action |
| Allow | The agent acts without asking, but on a production server it still asks |

On a production server you can allow an agent everything [for a while](#permission-for-a-while).

### Requests

When an agent needs permission, a card with the host and the exact command appears in the corner of the window.

![A request card](images/en/agent-request.png)

- **Allow:** once.
- **Deny:** the agent is refused.
- **Always allow:** do not ask about this again. Production servers and writing files have no such button.
- **For a while…:** only on a production server. It opens a second step where you choose the time: see [Permission for a while](#permission-for-a-while).
- **Always for “name”:** only on a request for logs. The agent may then read the logs of the container with this name on this host without asking, also after the container has been created anew. It allows nothing else. Production servers have no such button.

If the Boxfish window is not in front, you get a system notification. Click it to open the window. The notification does not contain the command. You can turn it off in Settings → Agents.

**Actions taken without asking** have a notification of their own, shown even while the window is open. It says that an agent ran a command, wrote a file, or started, stopped or restarted a container without asking you: because of “Always allow”, by a [permission for a while](#permission-for-a-while) or on a host with the access “Allow”. It does not tell about what you allowed yourself, or about reading files, logs and the terminal.

- **What it says:** the agent, the host, the kind of action and how it ended. A command that was cut off or has an exit code other than 0 counts as an error. The command, the file path and the agent's explanation are never included. The agent chooses its name itself.
- **Frequent actions** are gathered into one notification with a counter, which is updated every 10 seconds. If some of them failed, it says how many.
- **Click it** to open the Agents page with the line of the journal about that action. If there were several, it is the last one, or the last error if there were errors.
- **When Boxfish starts again,** the earlier notifications of this kind go away. The actions stay in the journal.
- **To turn it off** separately, use Settings → Agents → “Notify about actions taken without asking”.

Without an answer a request waits five minutes and is then denied. If it was [sent to Telegram](#answering-from-telegram) and came from Claude Code, it waits 15 minutes. Other agents (Codex, for one) give up sooner by themselves, so for them it stays five. The agent also names its role, and Boxfish adds the name of the project folder: both show on the card and in the journal. The explanation on the card was written by the agent, so decide by the command and not by the explanation.

Sometimes a request is already allowed, but the Mac asks whether to give Boxfish the saved password of the host. The card and Telegram then say “The Mac is waiting for an answer to its keychain”. It can only be answered in the system's window on that Mac. Boxfish waits a minute and a half: if you answer in time, the request runs; if you deny it or do not answer, the agent gets an error and the request does not run later. Other requests are not held up, unless their hosts need a password from the keychain too.

### Permission for a while

When an agent has a lot to do on a production server, you do not have to answer every request. Press “For a while…” on the card and choose 15 minutes, 1 hour or “Custom…”: from 1 minute to 24 hours, a whole number. Nothing is chosen beforehand. The card shows until when the access will last and which requests will run at once, and the button names the time: “Give access for 45 minutes”. Enter in the field gives nothing.

Until the time is up this agent does **everything without asking** on this server: runs any commands, reads and writes files, reads the terminal and logs, starts, stops and restarts containers. It can delete data too. Questions about the server's key, a password or a code still come to you.

- **To whom:** only to the connection of the agent that sent the request, and only on this server. Another agent, even with the same name, and the same agent after it reconnects ask again.
- **Always in sight:** a red strip under the tabs shows the agent, the server and the time left. When the names do not fit, a long name of the agent is shortened first, and the server keeps the beginning and the end of its name; point at the strip to see both in full. The Agents page has the list “Allowed for a while” instead, its names are shortened the same way, and the host says “no questions”.
- **Take back:** a button on the strip and in the list. It also cuts short what the agent is doing by this permission right now: Boxfish asks the server to end the command. A program that ignores such a request or went to the background may keep running. A start, stop or restart of a container that has begun is finished on the server, so that the container is not left down halfway. Actions you allowed separately are not cut short.
- **It ends by itself:** when the time is up, the agent disconnects, Boxfish closes, you press “Stop all” (“Resume” does not bring it back), the host is deleted or hidden from agents, or its address, user, route or “Production” mark changes. Neither sleep nor a changed clock makes it longer. An action that began in time is finished. But if the agent disconnects or cancels its command, or you press “Stop all”, Boxfish asks the server to end a command that runs by the permission.
- **In the journal:** such actions are marked “By temporary permission”, and giving it and its end are lines of their own.

A permission for a while can only be given in the Boxfish window, not from Telegram. Boxfish tells the agent neither that it was given nor for how long.

### Control

![The Agents page](images/en/agents.png)

The Agents page shows who is connected, what is always allowed and a journal of all actions. Click a line of the journal to see the whole command, the agent's explanation and the server's answer. Answers are kept encrypted for 30 days: they can only be read under your account. On a Mac the key is in the keychain: if the keychain does not give access to it, answers are not saved and can only be seen while Boxfish is open. Saving is turned off in Settings → Agents, and “Clear” above the journal deletes everything at once. The search above the journal looks through commands, hosts, agents and answers. Next to it you choose the host and the time: an hour, today, 7 days or your own period, for example from `12-25 09:00` to `12-25 18:30`. An “always” permission can be taken back. “Stop all” stops the agents, “Resume” lets them work again.

An agent can: list the hosts it may use, run a command, look at a folder, read and write a file, see and run snippets (the agent gives the values of their variables, and what you see, what goes to the journal and what you allow is the finished command; “Always allow” covers exactly that text), read the text of an open terminal, learn the state of a server, list containers and read their logs, start, stop or restart a container.

### Docker and the state of a server

| What the agent asks for | “Ask” and production | “Allow” |
| --- | --- | --- |
| State of the server: system, uptime, processor, memory, disks, whether there is Docker | no question | no question |
| List of containers | no question | no question |
| Log of a container | a question (or an “Always for” rule) | no question (production asks) |
| Start, stop, restart | a question every time | a question every time |

While a [permission for a while](#permission-for-a-while) is on, none of these ask on that server.

- The state and the list run only fixed commands of Boxfish itself, with nothing from the agent in them. Each can be asked at most six times a minute per host. A new server still asks you about its key and password.
- The card shows which container it is, its state and the exact command with the full id. Exactly that runs: if the container is gone or has been created anew meanwhile, you get an error and no other one is touched.
- A log is given as one piece, never followed: the last 200 lines by default, 2000 at most. Boxfish searches the lines itself; the search text never reaches the server.
- After a start, stop or restart the agent gets the new state and the last 20 log lines.
- These actions cannot remove containers or run commands inside them, and never use `sudo`. An ordinary command (`docker …` through “run a command”) follows the access of the host as before.

> If a server is set to “Allow”, the agent can run any command there, including one that deletes data. Use this only where losing something does not matter.

### Answering from Telegram

When you are away from the computer, a request of an agent can come to you in Telegram, and you can answer it there.

**Setting it up**

1. In Telegram open `@BotFather`, send `/newbot` and give the bot a name. BotFather sends you a token.
2. In Boxfish open «Agents» → «Telegram», paste the token and name this computer: the name is in every message. Press «Next».
3. Send your bot the code from the window. The code works for 5 minutes; «Copy code» puts it on the clipboard without the space. From then on the bot listens only to you, and only in the private chat.

**Each computer needs its own bot.** Telegram gives the messages of a bot to one program only. If two computers use one bot (or something else is using it), Boxfish says so on the «Agents» page: make another bot for the second computer.

- **Send agents' requests:** the main switch.
- **Only when I am away from the computer:** on from the start. Away means that the mouse and keyboard have not been touched for 2 minutes, or the screen is locked. A request that is already waiting when you leave is sent at that moment. The card says what to expect: «It will go to Telegram when you leave the computer» or «Sent to Telegram».
- **Test:** a trial message.
- **Turn off:** Boxfish forgets the token, you and the name of the computer.

**What a message holds:** the agent, the computer, the project and the role (the agent names them itself, nothing checks them), the name of the host and the production mark, the reason, the exact command (or path, or container with its state) and until when it waits. The buttons have the same words as on the card; there is no «Always allow» and no «For a while…». While a [permission for a while](#permission-for-a-while) is on, requests under it do not come to Telegram. A production server takes two presses: after the first come «Yes, do it» and «Back». When the request is answered (on the phone or at the computer), withdrawn or out of time, the same message changes: who answered, when and how it ended, and the buttons go.

**Reject only:** writing a file, a command that does not fit whole into the message, and text with hidden characters can be allowed only on the computer. When a connection needs a password, a key, a code or a check of the server's key, you get a short notice without buttons: answer it at the computer.

**What goes through Telegram's servers.** A chat with a bot is not end-to-end encrypted: Telegram can read it. The messages hold everything listed above, commands and host names included. Boxfish does not send output, logs, file contents, the addresses and user names of servers, or passwords. What the agent itself wrote into a command or a reason goes as it is. The token of the bot is kept in the protected storage of the system. Whoever gets into your Telegram can answer requests.

On a Mac the record of the connection is in the keychain. If the system asks whether to give it to Boxfish, answer, and Telegram connects by itself, without a restart. If you deny it, the record stays where it is: open «Agents» → «Telegram» and press «Try again».

When Telegram cannot be reached, requests on the computer work as usual.

## Settings

### Appearance

**Language.** English, Russian or the same as the system. It changes at once, with no restart. Journal entries that are already saved stay in the language they were written in.

A built-in theme cannot be changed: click “Make a copy” and change the colors in the copy. “Export” saves a theme to a file, “Import” loads one. With “Switch together with Windows” (on a Mac “Switch together with macOS”) the light theme is used by day and the dark one at night, if the system is set up that way.

### Terminal

- **Font and size.** The list has the monospaced fonts installed on the computer.
- **Cursor.** Block, bar or underline, blinking or not. A program on the server can choose its own.
- **Lines of history.** How much output to keep: from 1,000 to 100,000 lines. If you lower it, old lines are deleted at once.
- **Copy on select.** The text is copied as soon as you release the mouse button. The right button then only pastes.
- **Right mouse button.** Paste or menu.
- **Reconnect when the connection is lost.** On from the start. Without it you get a “Connect again” button.
- **Server status.** Whether to show the processor, memory and disk below the terminal.

Open terminals change at once.

### File settings

**External editor.** Boxfish finds VS Code, Cursor, Windsurf, VSCodium, Zed, Sublime Text, Notepad++, JetBrains editors and Notepad by itself. If yours is not in the list, choose “Another program…” and point to its `.exe`. On a Mac Boxfish looks for VS Code, Cursor, Windsurf, VSCodium, Zed, Sublime Text and PhpStorm in the Applications folder.

**Keep previous versions of files.** On from the start. Versions are kept for 30 days and take no more than 500 MB together: when there is not enough room, the oldest are deleted. They are encrypted and can only be read under your account. On a Mac the key is in the keychain. If the keychain does not give access to it, Boxfish does not save the file to the server and says why: restart Boxfish and allow access, or turn off keeping versions. A file is kept byte for byte, so its encoding is not damaged. Files replaced by an upload and changes made by agents are not kept. If you turn this off, no new versions are written and the old ones stay until their time is up.

**Previous versions that are not encrypted.** This line appears only on a Mac, if the versions were written by an old Boxfish that could not encrypt yet. “Encrypt” replaces them with encrypted ones, “Delete” deletes them after a question. If you do nothing, they stay readable and are deleted by the usual 30-day rule.

### Confirm that it is you

Only on a Mac: Settings → Agents. Off at first. macOS asks for Touch ID, Apple Watch or the password of the Mac, whichever is available; the password is enough. It asks:

- **When you run your own snippet with ▷ on a production server:** at most once in 5 minutes. It asks sooner after sleep, a locked screen, switching to another program, a refusal or a restart of Boxfish. Pasting a command without running it is not checked.
- **When you open a terminal inside a container, or start, stop or restart it, on a production server** from the Boxfish window: the same, and the confirmation is shared with snippets. Confirm one of these, and none of them asks for the next 5 minutes.
- **When you “Allow” an agent's request to a production server or press “Give access for…”:** every time. While a permission for a while is on, the system does not ask about the agent's actions themselves. “Deny” and “Stop all” work without a question. An answer from [Telegram](#answering-from-telegram) does not ask this: it takes two presses there instead.
- **When you turn this setting on or off, or remove the “Production” mark from a host.**

If you cancel the question or it fails, nothing is run, and the agent's request keeps waiting until its time is up.

> This protects against a stray click and against a person at your open Mac, not against a program running under your account: that could change `settings.json`. Commands typed in the terminal are not checked either.

### Your own shortcuts

1. Open Settings → Shortcuts and click a shortcut.
2. Press the new one. It needs `Ctrl`, `Alt` or a key from `F1` to `F12`, on a Mac also `Cmd`. `Esc` cancels.
3. If the shortcut is taken, Boxfish says by what. “Take it” takes it away from the other command.

The cross turns a shortcut off, the arrow next to it restores the default. Your shortcut also works in the terminal, so it no longer reaches the server. One exception: if you set “Copy” to `Ctrl+C`, then with nothing selected `Ctrl+C` interrupts the program as usual.

## Closing the window on Windows

The close button and `Alt+F4` only hide the window: terminals, tunnels and agents go on, unsaved files stay open. The first time, a notification says so. To quit the program, choose “Quit Boxfish” in the menu of the icon. If there are open shells, tunnels that are on or unsaved files, Boxfish shows the window and asks first.

**The icon by the clock** is there while Boxfish is running. Windows may put a new icon under the `^` arrow: drag it from there to the clock to see it always. The number on the icon is how many requests of agents wait for an answer. A left click opens the window, a right click shows the menu:

- **“Agent requests”** opens the window with the card. You can allow or deny only in the window.
- **Tunnels.** A check mark stands by those that work, a click turns one on or off. If a password or an answer about the server's key is needed, the window comes forward. See the reason of an error on the Tunnels page.
- **Recent hosts,** up to five, and “New Connection…”. Production servers are marked “production”.
- **“Open Boxfish”** and **“Quit Boxfish”.**

To make the close button quit the program, switch off Settings → Appearance → “Keep running after the window is closed”. The icon stays while the program runs. If the icon could not be made, the close button quits Boxfish.

## One window and start arguments

If Boxfish is already running and you start it again, there is no second window: the first one comes to the front, whether it is hidden, minimised or just covered by other windows. If it does not answer, Boxfish says so and opens nothing: wait, or end the hung program. A Boxfish with another data folder (`BOXFISH_DATA_DIR`) is a separate one and opens on its own. On a Mac this also holds for running the file inside `Boxfish.app` itself and for `open -n`.

`boxfish mcp` is what agents start. `boxfish --help` and `boxfish --version` print the help and the version and open no window. For an unknown argument Boxfish prints the help as an error and exits with code 2.

## Shortcuts

These are the defaults. You can [change](#your-own-shortcuts) those in the first two tables.

### Everywhere

| Keys | Action |
| --- | --- |
| `Ctrl+K` | Quick search |
| `Ctrl+F` | Find a host |
| `Ctrl+Tab`, `Ctrl+Shift+Tab` | Next and previous tab |
| `Ctrl+1` … `Ctrl+9` | Tab by number |
| `Ctrl+Shift+H` | Open the host list |
| `Ctrl+W` | Close the tab |

### In the terminal

In the terminal `Ctrl+K`, `Ctrl+F` and `Ctrl+W` go to the server, so add `Shift` to them.

| Keys | Action |
| --- | --- |
| `Ctrl+Shift+C`, `Ctrl+Shift+V` | Copy, paste |
| `Ctrl+Shift+A` | Select all |
| `Ctrl+Shift+F` | Find in the output |
| `Ctrl+Shift+K` | Quick search |
| `Ctrl+Shift+D`, `Ctrl+Shift+E` | Another terminal on the right, below |
| `Ctrl+Alt+arrow` | Go to the next terminal of the tab |
| `Ctrl+Shift+W` | Close the terminal |

### In the host list

| Keys | Action |
| --- | --- |
| Arrows | Choose a host |
| `Enter` | Connect |
| `Delete` | Delete, after a question |

### In the files

| Keys | Action |
| --- | --- |
| `←`, `→` | Collapse and expand a folder |
| `Alt+↑`, `Alt+←` | One folder up, back |
| `Alt+Home` | Home folder |
| `Enter` | Open |
| `F2` | Rename |
| `Delete` | Delete, after a question |
| `F5` | Refresh |
| `Ctrl+A` | Select all |
| `Ctrl+C` | Copy the path |
| `Ctrl+S`, `Ctrl+W` | In the editor: save, close |

### On a Mac

Commands of the program use `Cmd`. Any `Ctrl` in the terminal goes to the server, except `Ctrl+Tab`.

| Keys | Action |
| --- | --- |
| `Cmd+K` | Quick search |
| `Cmd+F` | Find a host; in the terminal find in the output, in the editor find in the file |
| `Ctrl+Tab`, `Ctrl+Shift+Tab` | Next and previous tab |
| `Cmd+1` … `Cmd+9` | Tab by number |
| `Cmd+Shift+H` | Open the host list |
| `Cmd+W` | Close the terminal, tab or file in the editor |
| `Cmd+C`, `Cmd+V`, `Cmd+A` | Copy, paste, select all |
| `Cmd+D`, `Cmd+Shift+D` | Another terminal on the right, below |
| `Cmd+Option+arrow` | Go to the next terminal of the tab |
| `Cmd+S` | Save the file in the editor |
| `Cmd+Backspace` | Delete a host or file, after a question |
| `Option+↑`, `Option+←`, `Option+Home` | In the files: one folder up, back, home folder |
| `Cmd+M`, `Cmd+H` | Minimize the window, hide Boxfish |
| `Cmd+Q` | Quit Boxfish, after a question if shells are open or tunnels are on |

`Option` with a letter goes to the server as `Alt` in the terminal: `Option+B` and `Option+F` move the cursor by words. So you cannot type a special character with `Option` in the terminal.

**Closing the window.** The red button only hides the window: terminals, tunnels and agents go on working, and unsaved files stay open. Bring the window back by clicking the Boxfish icon in the Dock or from the menu bar. To quit the program, press `Cmd+Q` or choose “Quit Boxfish”. If there is no icon in the menu bar, the red button quits Boxfish, with the same question as `Cmd+Q`.

**Menu bar.** The Boxfish icon is at the top right of the screen. A number next to it shows how many agent requests are waiting. Its menu has:

- **Agent requests:** opens the window with the card. You can only allow or deny in the window.
- **Tunnels.** Running ones have a check mark; a click turns a tunnel on or off. If a password or an answer about a server key is needed, the window comes to the front. The reason for an error is on the Tunnels page.
- **Recent Hosts,** up to five, and “New Connection…”, as in the Dock menu.
- **“Open Boxfish”** and **“Quit Boxfish”.**

**Dock.** The Boxfish icon shows the number of agent requests that are waiting. When a new one comes and Boxfish is not in front, the icon bounces once. Notifications about requests and the bounce are turned off together in Settings → Agents; the number stays. A right click on the icon shows up to five hosts you connected to last and “New Connection…” (the same as `Cmd+K`). The chosen host opens in a new tab. Production servers are marked with the word “production”.

## If something does not work

**It does not connect.** Click “Show details”: you will see at which step it stopped and what the server answered.

**“The server key has changed”.** This happens after a server is reinstalled, but an intercepted connection looks the same. Find out the reason. If the key was changed on purpose, delete the line whose number Boxfish named from `~/.ssh/known_hosts` and connect again.

**The agent does not see Boxfish.** Check that Boxfish is running and that the path to Boxfish in the agent's settings is right. Restart the agent after adding the server.

**The agent does not see a host.** “Agent access” in the settings of the host is “None”.

**The agent waits for a long time.** Most likely a request card or a password question is open in the Boxfish window.

**A tunnel has an error.** The port on the computer may be used by another program. Choose another one.

**Move the settings to another computer.** Copy the folder `%APPDATA%\Boxfish`, on a Mac `~/Library/Application Support/Boxfish`. It has no passwords and nothing from `~/.ssh`: you will have to type the passwords again and move those keys separately. Keys from the “Keys” section will not open on the other computer: save them to files first and add them there again.
