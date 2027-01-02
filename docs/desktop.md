# The desktop app

The desktop app is BMO's web console in a window of its own that carries a Jake agent inside it. It is
the second way a person's machine is joined to the hub, beside the one-line install (docs/install.md),
which stays as it is. This document is the canonical statement of the app, the remote controller; the
`desktop` crate built without features answers to it. The same crate built with its `all-in-one` feature is
the all-in-one app, which installs and runs the whole BMO set on the person's own machine (docs/all-in-one.md).

## What it is

- **The hosted console in a window, of the person's own server.** The main window loads the console a
  deployment serves, not a copy bundled into the app: the console is rendered on its server and relays
  through that server, so only the hosted one works. Which deployment is the person's to say: its
  address is a setting, `consoleUrl` in the app's `settings.json` under the app's per-user config
  directory, and a build carries no deployment's address, so the app asks for it on its first run
  (「The server」).
- **A built-in agent while the app runs.** The app runs the agent crate as a library on its own
  runtime, under the person's own machine credential, so the machine is reachable through the hub for
  as long as the app is open, with the same shells, transfers and streams an installed agent offers.
- **A window with no frame of its own.** The window carries no native title bar and no menu bar; the
  console draws the window's top bar and its controls itself (「The window's frame」).
- **A tray icon.** The tray opens the console again, opens another window, changes the server, shows the
  agent's state in its tooltip, turns starting at sign-in on and off, on Windows cuts every controller of the
  PC and lets them back (「Operating the PC」), and quits. Quitting stops the agent. Once the app has updated
  itself the tray's menu opens with a quiet line naming the version it now runs (「Updating quietly」).
- **Settings of its own,** set in the console's own settings while the console runs in the app:
  whether control is kept while the PC is locked, what closing the window does, starting at sign-in,
  starting in the tray, keeping the PC awake, which channel its updates come from, and the server it
  connects to (「Settings」).
- **More windows beside the first.** The tray opens another window on the console's first page, signed
  in as the first window is, so another room or screen stands beside it; only the last shown window's
  close follows `closeToTray` (「More than one window」).
- **One copy at a time.** A second launch brings the running copy's window forward and exits, since two
  copies would hold one name twice.

## The crate and its workspace

- **`desktop` is a Cargo workspace of its own inside this repository,** reading the agent crate by its
  path, so the app and the installed agent run the same code with no dependency across repositories.
- **Seeing and working the PC is a crate of that workspace,** `desktop/control` (「Operating the PC」). It also
  builds BMO Specter, the engine and the relay a PC without the app runs.
- **It stands outside the root workspace for two present reasons.** The root workspace is what the
  hub's deployment builds and lints in full, every package of it, and that build must need no webview
  system libraries and pay no webview build time. And the root's release build aborts on a panic,
  while the app is built with unwinding so that a panic in the agent ends only the agent's task.
- **Its checks are run apart:** its own `package.json` holds them as its `check` script, which lints, formats
  and tests it, the remote controller's build and the all-in-one's, on a machine that has the webview
  libraries (on Linux, WebKitGTK 4.1 and its development files); `bun run check:desktop` at the root runs it.
  It lints `desktop/control` for Windows too, with cargo-zigbuild and zig.
  `bun run check` stays the whole check of the root workspace and the console. BMO's testbed runs the folder
  as a project of its own (`testbed.toml`), so the whole suite runs these checks beside the root's crates and
  test files.

## The agent as a library

- **The agent crate is a library as well as the `jake` executable.** The executable reads `agent.env`
  and runs as it always has; the library entry is what the app calls.
- **The entry takes its configuration in memory:** the hub URL, the agent's name and its credential,
  with every other setting at the default an empty `agent.env` would give, and the instance and the
  machine fingerprint its hello carries where the caller names them (docs/architecture.md, 「Many
  agents, one hub」). It reads no file and no environment variable; the caller reads the fingerprint
  through the library's own reading of it (docs/architecture.md, 「The machine's fingerprint」).
- **It runs on the caller's runtime** and ends when the caller's stop signal resolves, when the hub
  sends a leave, or, where the caller asked for it, when the hub hands the agent's name to another
  connection, refuses it because another instance holds the name, or refuses it because an agent of
  another name holds the machine. Its answer says which ended it, and names the holder of the machine.
- **It hands the caller the streams to a port the caller serves,** each a pipe inside the process, the port
  offered in the hello and no TCP port opened (docs/architecture.md, 「Carrying a byte stream」). The app serves
  port 7575 this way, where the PC is seen and worked.
- **It reports its link as it goes:** connecting, attached, refused by the hub, or unable to reach it,
  through a watch the caller reads.
- **It reports how much work it carries for the hub:** the commands still running, the transfers under way and
  the streams open, as a count through a second watch, which reads 0 while no connection stands. A port it listens
  on for streams back carries nothing until a connection comes in. The app reads it to tell when it is idle
  (「Updating quietly」).
- **It passes on the hub's release notices where the caller asks for them:** its hello then offers `release`, and
  each `release` frame the hub sends wakes a third watch the caller reads (docs/protocol.md, 「Release notices」;
  「Updating quietly」). The `jake` executable asks for none.
- **It says what it would launch for a command without launching it:** for an exec frame and a
  platform, the program, its arguments, the directory and the environment overlay. The crate's
  `exec-invocation` example prints that for a frame on standard input, which is how the hub's
  contract tests hold a Windows launch, WSL's among them, on a Linux machine.
- **A leave asks nothing of the machine.** The library does not uninstall anything; the executable
  runs its departure after the entry answers that the hub sent a leave, and the app forgets its
  credential and pairs afresh instead (「Keeping the agent running」).

## The server

The server is the BMO deployment the person uses: its console, the account service behind it and the
hub its machines attach to. The app reaches all three through the console's address alone.

- **A build carries no deployment's address.** The address is `consoleUrl` in the app's settings, and an
  app whose settings name none shows the bundled page, which asks for it before anything else runs: no
  console is shown, no pairing is asked for and no agent starts.
- **The page asks for 「BMO 서버 주소」** in one field, with what it accepts said under it, and 연결. An
  address with no scheme is read as `https://`. It must be HTTPS, or plain HTTP on this machine alone,
  `localhost` or a loopback address; it is kept as the base its paths join onto, ending in a slash, with
  no query or fragment.
- **The address is checked to be a BMO console before it is kept.** The app reads the console's
  `api/desktop/release` under it, the desktop app's release read every console answers with no sign-in
  (bmo-web's `docs/web.md`, 「Access」), and takes the address only where the answer is a JSON object
  holding `release`. No answer, or any other answer, is refused with the reason under the field, in the
  person's words: that the server cannot be reached, or that it is no BMO server, with the status it
  answered.
- **A kept address is written into the settings, and the app starts again on it,** so the console, the
  window's navigation and the console's bridge are all made from the one address as the app starts
  (「The window and what the console may call」). The new start finds no credential for that server and
  pairs, as on any first run (「Pairing」).
- **The server is changed in two places:** 서버 변경 in the tray, which opens the same page with the
  current address filled and 취소 back to the console, and the server's row in the console's own
  settings section, through the bridge (「Where the settings are set」). Both go the same way: the
  address is read and checked as above, written, whatever an earlier app kept for the server before is
  deleted (「The credential lives with the run」), and the app starts again on the new one and pairs. The address the app already runs on changes nothing.
- **Why it starts again:** the bridge is a capability granted to the console's origin, and the webview
  runtime grants capabilities but withdraws none, so the old server's grant would stand beside the new
  one for as long as the app ran. A new start grants the new origin alone.

## Pairing

The app never asks for the shared secret and never shows a credential. It obtains a machine credential,
`<name>.<mac>` (docs/architecture.md, 「Configuration and secrets」), through the console's device pairing, approved
with the session of the account signed in on the app's own window: signing in there is all the person does, with no
code shown or typed and nothing confirmed. The sign-in is the authentication; each run of the app pairs afresh and
keeps nothing past it.

```mermaid
flowchart TD
  A[Console page in the app's window] --> B[Page asks the app for its pairing code]
  B --> C[Rust side asks the console for a pairing, naming the PC]
  C --> D[Person signs in; the sign-in carries the code]
  D --> E[Console approves the pairing for that account]
  C --> F[Rust side reads the pairing]
  E --> F
  F -->|approved for the account signed in| G[Credential held in memory for this run]
  G --> H[Agent starts]
  F -->|expired or failed| I[Local page offers to sign in again]
```

- **The contract with the console.** A pairing is asked for with an unauthenticated
  `POST /api/desktop/pairings` under the console's address, whose JSON body names the PC: `machine`, the machine
  fingerprint the agent's hello names (below), and `computer`, the PC's computer name, each left out where it cannot
  be read. It is answered with the pairing's id, a short code and how many seconds to wait between reads. The app
  reads `GET /api/desktop/pairings/<pairing>`: 202 while waiting, 200 with the account it was approved for, the
  machine's name, its credential and the hub's URL once approved, which is answered once only, and 410 once the
  pairing expired. A pairing expires after ten minutes.
- **The page never touches the credential.** The Rust side asks for the pairing and reads it over its own HTTPS
  client; the page is handed the pairing's code alone, the console's own way to approve it, so the credential never
  passes through the page's JavaScript.
- **Each PC is its own node.** The console names each PC's machine by its fingerprint, so two PCs signed in on one
  account attach as two nodes and never push each other off the hub, and shows each node by its PC's computer name
  (bmo-web's `docs/accounts.md`, 「Desktop pairing」). The computer name is read from the registry on Windows and as
  the host name elsewhere.
- **The answer is checked before it is held:** the credential must name the machine the answer names,
  and the hub's URL must be a WebSocket address.
- **The hub's address comes from the server, at pairing.** The approved answer carries the hub's URL,
  which the account service names from its own setting for the hub its machines attach to (bmo-web's
  `docs/boundary.md`, 「Desktop pairing」); the app holds it with the credential and dials it. The build
  carries no hub address, so each person's app reaches the hub of the server it paired with.
- **The built-in agent announces itself as the app's.** The version in its hello is always
  `desktop-<version>`, the app's own version behind the prefix `desktop-`. The prefix is a contract:
  the account service reads it to list the machine's kind as desktop, and it is what tells the
  built-in agent from an installed one, whose version names its build. The hub orders no update onto
  such a version (docs/install.md), since the app brings its agent along with its own updates.
- **Its hello names the app's own instance,** an id the app makes once and keeps in `agent-instance` in
  its config directory beside `settings.json`, so the hub tells it from an installed agent of the same
  name (「One agent per name」). Where the file cannot be written the app makes an id for this run alone.
- **Its hello names the machine** by the same fingerprint an installed agent on the machine reports,
  read as the app starts: from the registry's `MachineGuid` and computer name on Windows, so two PCs
  cloned from one image are two machines, from the machine id on Linux, and inside WSL from the Windows
  host's ids, kept once read in `agent-machine-fingerprint` beside `agent-instance`.
- **A pairing that fails is offered again,** by the local page's 다시 로그인 and 다른 계정으로 로그인, which open the
  console's sign-in page in the window, the second signing the account signed in out first; the app never asks the
  console for pairings in a loop of its own.

## Signing in on the app

The node stands for as long as the app is open and somebody is signed in on it, as that person's account. The
console tells the app who is signed in, and the app serves the credential of that account alone, obtained in this
run.

- **The console tells the app every change of who is signed in,** through the bridge's `desktop_session`, with the
  account's id or none (「The window and what the console may call」): once its page has the bridge, at each sign-in
  and at each sign-out. The app keeps what it was told for as long as it runs.
- **A sign-in connects at once.** Where the app holds no credential approved for the account signed in, which at a
  run's first word from the console is always so, it asks a pairing and answers its code, which the console
  approves with the account's session; the app holds the approval only where it names that account, so a sign-in
  that changed meanwhile never takes the PC for the wrong one. A session the window kept from an earlier run counts
  as a sign-in, so an app started in the tray with its window hidden connects as its hidden page loads. While it
  waits the local state reads as connecting this PC.
- **The sign-in page asks the code before the person signs in,** through the bridge's `desktop_pairing`, and the
  sign-in carries it, so the console approves the pairing as it makes the session. A code is reused while its pairing
  has more than a minute left, and a fresh pairing asked past that.
- **A sign-out stops the agent and detaches the node,** and the local page says that signing in connects the PC.
  The credential is held for the rest of the run, so the same account signing in again attaches at once. Closing the
  app ends the node and the credential with it, as the built-in agent runs only inside the app.
- **A credential the hub refuses or a machine it removes is paired afresh once.** The app stops the agent, forgets
  the credential and shows the console again, whose page tells the account signed in once more and approves the
  fresh pairing; the console gives a removed PC a fresh name. A credential refused or removed again before it ever
  attached is not paired again by itself: the state stays refused, or removed with a way to sign in. An attach makes
  the next refusal pair afresh again.
- **Every failure leaves a way to sign in.** A pairing that expired, a console that cannot be reached, a credential
  that cannot be kept and a machine the hub removed each show the local page with 다시 로그인 and 다른 계정으로
  로그인. The local page also offers 콘솔 열기, so no state leaves the person without the console's sign-in.
- **No failure holds the window.** The local page opens by itself once for a kind of state that waits on the person;
  the same kind coming back, a pairing that fails again after the person went back to the console among it, leaves
  the console shown, and only a state of another kind, or any after a machine was served, opens the page again. The
  tray's 콘솔 열기 and 서버 변경 stand in every state, and each start begins on the console, whose sign-in asks a
  fresh pairing.

## Opening from a link

The console's join page, the page a newly invited person opens, offers 「앱에서 열기」, a link that opens the
installed app on the inviting server and pairs it to the invitation's account with no code typed and no
sign-in (bmo-web's `docs/web.md`). The link carries no secret but the invitation, which is good for one
account's joining once, and the app accepts no other.

- **The link's form** is `bmo://connect?server=<console address>&invite=<invitation token>`, both values
  URL-encoded. The app reads it strictly and refuses anything else, with nothing done: a scheme other than
  `bmo`, an action other than `connect`, a port, a user, a path or a fragment beside it, and any parameter but
  exactly one `server` and one `invite`. The server must be an `https://` address, or plain HTTP on this
  machine alone, as the server page allows (「The server」), with no user or password in it; it is taken as the
  same base the server page keeps, ending in a slash, with no query or fragment. The invitation is exactly 48
  lowercase hexadecimal characters. A refused link is written to the log, without the invitation, and the
  person is told in a native message box that the link cannot be opened, and why.
- **The scheme is the remote controller's alone.** The installer registers `bmo` for the person: the NSIS
  installer under the person's own classes in the registry, the deb's desktop entry as the handler of
  `x-scheme-handler/bmo`. The Linux bundles' desktop entry is the crate's own template, `linux/main.desktop`,
  the bundler's default with `%u` on its `Exec` line, since a launcher hands a link to an entry only through a
  field code; the AppImage carries the same entry. An AppImage is installed by no one, so the app registers
  itself as the handler each time it starts as one, and a development build does the same on Windows and Linux. The all-in-one registers
  no scheme: it runs a BMO set of its own and joins no other server, and two apps claiming one scheme would
  leave the system to pick either.
- **A running app takes the link itself.** The system starts a new copy with the link as its one argument;
  that copy hands it to the running one and exits (「What it is」, one copy at a time), and the running one
  brings its window forward and acts on it. An app the link starts acts on it as it starts. An app started
  again by a quiet update (「Updating quietly」) is handed its first start's arguments again, and ignores a link
  among them, since that link was acted on before.
- **A link to the server the app runs on pairs at once.** The invitation is handed to the app's course: a
  pairing open or opening is approved with it, and a course stopped on a failed pairing pairs again with it.
  Where the app holds a credential for that server already, there is nothing to pair, and the app never passes
  the link over unsaid: a native message box says 「이 PC는 이 BMO 서버에 이미 연결되어 있습니다. 초대받은 계정으로
  연결하려면 앱에서 그 계정으로 로그인합니다.」 and changes nothing, since a sign-in on the app connects the PC for
  the account signed in (「Signing in on the app」).
- **A link to another server asks first.** A native message box asks 「이 서버에 연결할까요?」 with the server's
  host under it, with the system's own Yes and No, and says where a server is already set that its connection
  is forgotten. No changes nothing. Yes changes the server as the server page does (「The server」): the address
  is checked to be a BMO console, written, the old server's credential forgotten, and the app starts again on
  it; a check that fails says why in a message box and changes nothing. One question stands at a time; a link
  to another server pressed while it is asked is ignored.
- **The invitation outlives that start in a pending file** beside `settings.json`, `pending-invitation.json`,
  written just before the app starts again and holding the server, the invitation and when it expires, ten
  minutes on. The new start reads it and deletes it before anything else, so it is acted on once at most, and
  takes the invitation only where it is not expired and names the server the app now runs on. The new start is
  given none of the link's arguments, so nothing but the file carries it. On Unix the file is readable by the
  person alone.
- **Pairing bound to the invitation.** Holding an invitation fresh within ten minutes of its link, the app
  opens its pairing as always (「Pairing」) and approves it itself, with an unauthenticated
  `POST /api/join/<invitation>/pair` under the console's address whose JSON body names the pairing's `code`. The
  console answers 200 with the machine's name, and the app's own read then holds the credential, approved for the
  invitation's account. The invitation is used once and then dropped. The node attaches once that account signs in
  on the window, as any account's does (「Signing in on the app」).
- **A refused invitation falls back to the sign-in.** The console refuses with a 4xx whose JSON body's `message`
  is already in the person's words: the invitation's account already active, the pairing closed, the invitation
  not found. The app then shows the console in its window and that message in a message box, with the line that
  signing in on the app connects the PC.

## The credential lives with the run

- **The credential is held in the app's memory alone,** for the run that paired it: the account it was approved
  for, the machine's name, its credential and the hub's URL. It is never written to a file or to a credential
  store, so a run ends with nothing left to dial with, and no credential from an earlier run is ever presented to
  the hub.
- **What an earlier app kept is deleted.** Apps before this one kept the machine in the operating system's
  credential store, under the service `io.ahas.jake.desktop` and the console's origin as its account; each start
  deletes that entry for the server it runs on, and changing the server or connecting this PC again deletes it for
  the server before. A store that cannot be reached is written to the log and changes nothing else.

## Keeping the agent running

- **The agent runs as one task the app supervises.** The app is built with unwinding, so a panic ends
  that task alone and the app stays up.
- **A task that panics is started again after a pause** that doubles from one second to a ceiling of
  five minutes, and returns to one second once a run has lasted ten minutes. The state reads as
  restarting while it waits.
- **A leave from the hub ends the built-in agent's machine:** the app forgets the credential and pairs afresh once
  (「Signing in on the app」); a leave again before the fresh machine attached stops the agent and offers to sign in
  again.
- **The state is shown** in the tray icon's tooltip and on the local page: starting, nobody signed in,
  connecting this PC, connecting it failed, connecting, attached, refused by the hub, hub unreachable, restarting
  after a fault, paused while the PC is locked, using the installed agent, another Jake serving this
  machine, switching to the built-in agent, given up to another agent of its name, and removed by the
  hub.
- **With no server named** the tooltip and the local page read as connecting to a BMO server, and the
  local page asks for its address (「The server」).
- **A state that waits on the person shows the local page in the main window,** in place of the
  console: a pairing that failed, the installed agent in use, another Jake
  serving this machine, the name given up to another agent, and the machine removed by the hub. Each stops the app's course until the person asks
  it to go on, and the local page is where that ask is made, beside the way back to the console. A
  state that needs nothing of the person leaves the console where it is.

## One agent per name

A person's machine is served by one agent at a time: the desktop app's built-in agent or an installed
Jake agent, never both attached at once, whatever names they carry. The hub keeps one connection per
name and one agent per machine, refusing a second install of a held name or of a held machine
(docs/architecture.md, 「Many agents, one hub」); the app keeps out of the way of an installed agent
before the hub has to.

- **The built-in agent serves beside an installed one, unless the settings leave the machine to it.** The setting
  설치된 Jake 사용 (`useInstalledAgent`, off by default) decides. Off, the built-in agent serves whatever is installed,
  and the installed agent is left as it is: the hub lets a built-in agent and an installed one stand on one machine
  together (docs/architecture.md, 「One machine, one agent」). On, the app looks for a Jake agent installed on the
  machine before the built-in agent starts — the running one first, on Windows by the agent's or the guard's
  single-instance lock in its data directory held by a live process, on Linux by the main process of the
  `jake-agent` user unit, whose executable's own folder holds the `agent.env` that names it; otherwise the default
  install, an executable with its `agent.env` in the install folder (`%LOCALAPPDATA%\Programs\jake` on Windows), or
  on Linux in the data directory (`~/.local/share/jake`) with the `jake-agent` user unit registered — and where it
  finds one the built-in agent stays off and the local page says the installed Jake serves, with 내장 에이전트 사용.
  Where it finds none, the built-in agent serves all the same. An install the app cannot see from where it runs, one
  inside a WSL distribution of the same PC, is never found, so it never holds the built-in agent off.
- **The setting is turned either way, and the app follows at once.** The console's desktop section turns it
  (「Where the settings are set」), and 내장 에이전트 사용 on the local page turns it off. Turned on while the built-in
  agent serves, the built-in agent stops and the app looks again; turned off while the installed agent holds it off,
  the built-in agent starts. The app never stops, uninstalls or changes an installed agent.
- **It yields to any agent that holds its name or its machine.** When the hub closes the built-in
  agent's connection as superseded by a new one, or refuses its hello because another instance holds
  the name, the built-in agent stops instead of redialling, and the local page says another agent of its
  name holds it. When the hub refuses its hello because another desktop app's built-in agent holds the machine, it
  stops the same way, and the local page says another app's built-in agent already serves this machine under the
  name the reason gives. An installed agent never holds the machine against it.
- **It comes back by itself once the other agent is gone.** While another agent holds its name or its machine, or
  the setting could not be turned to it, the app looks again a minute later, and every minute after, as well as
  when the page asks: the agent holding it disconnected or removed, the built-in agent serves the machine again with
  nobody pressing anything. A look that finds the same agent still holding it changes nothing the window shows: the
  local page is opened only when the state changes, so a console the person opened stays. A machine the hub removed,
  or a pairing that failed, waits for the person, since only a new pairing goes on from there.
- **The installed agent is unchanged:** it redials when superseded or refused, as it always has, and
  takes the name once the built-in agent has let it go.

## Settings

The app's settings are kept in its `settings.json`.

| Key | Setting | Default | Offered on |
|---|---|---|---|
| `keepControlWhileLocked` | Keep control while the PC is locked | on | Windows |
| `closeToTray` | Closing the window sends it to the tray rather than quitting | on | every platform |
| `startAtSignIn` | Start the app when the person signs in | off | every platform |
| `startInTray` | Start in the tray, with no window, when started at sign-in | off | every platform |
| `keepAwake` | Keep the PC from sleeping while the built-in agent serves | off | Windows |
| `useInstalledAgent` | Leave the machine to a Jake agent installed on it, the built-in agent off while one is found (「One agent per name」) | off | every platform |
| `updateChannel` | The channel updates come from, `stable`, `preview` or `nightly` (「The update channel」) | `stable` | every platform |
| `consoleUrl` | The server the app connects to, its console's address (「The server」) | none: the app asks for it | every platform |

### Reading and writing

- **A key the file does not hold takes its default.** A file that cannot be read whole, broken JSON, a
  value of the wrong type, a channel that is none of `stable`, `preview` and `nightly` or a `consoleUrl` that is no
  HTTPS address (plain HTTP on this machine aside), leaves the app on its defaults, with no server, and
  the reason in its log, and the console's section then says the file cannot be read and
  the app changes nothing, since writing it would overwrite the hand edit it could not read.
- **A byte-order mark at the file's start is read past,** since Windows editors and PowerShell write
  one before UTF-8; the app writes none.
- **A change is written the moment it is made,** the whole file replaced by a rename, so a reader never
  sees half of it. Every key the app does not know is written back as it was read, so a key a newer
  version wrote survives an older one.
- **Every setting takes effect at once,** with no restart but the server's: each is read again where it
  acts, at the next close of the window, the next lock of the session, the next sign-in, or at once where
  it holds something now (starting at sign-in, keeping awake, and the update channel, whose change asks
  its feed at once). A change of server starts the app again on the new one (「The server」).

### Closing the window

- **On, closing the last shown window hides it** and the agent carries on until the tray's quit; an
  additional window is destroyed whenever another window still stands shown (「More than one window」).
- **Off, closing the last shown window quits the app** as the tray's quit does: the built-in agent stops
  first, then the app exits.

### Starting at sign-in

- **The registration is per-user and needs no administrator rights,** made through the `auto-launch`
  crate: a run entry in the person's own registry hive on Windows, an autostart entry in the person's
  config on Linux. It is never the machine-wide run entry, even where the app runs elevated, since that
  one would start the app for every account. The entry names the app's executable in quotes, so a path
  with a space in it still starts. It fires at the person's sign-in, not at boot; on a machine that
  signs in by itself at boot the two are one moment.
- **The file holds the wanted state, and the registration is brought into line with it** whenever the
  setting changes and at every start of the app, so a registration a reset of the machine wiped is put
  back the next time the app runs. Where the file holds no value, the registration as it stands is
  taken as the setting and written into the file.
- **The tray's check item and the console's section show the one value:** a change from either is
  written to the file; the tray's item follows a change made in the console at once, and the console
  shows a change made from the tray the next time it reads the settings.
- **A registration the system refuses leaves the setting as it was,** with the reason shown where the
  change was made: beside the switch in the console, and in the log for the tray, whose item springs
  back.
- **Starting in the tray.** The registration starts the app with an argument that says it was started
  at sign-in. Started so with `startInTray` on, the app opens no window: the tray and the agent start as
  they always do, and the tray opens the window. Started by hand, the app always opens its window. A
  pairing needs the person, so one that opens shows the window however the app was started.

### The update channel

- **Three channels, each with a feed of its own** (「Releases」), taking the kinds of version bmo-chat's
  `docs/conventions.md` 「Versions」 states. `stable` takes the set's stable releases alone; `preview` takes its
  alphas, betas and release candidates as well; `nightly` takes every kind, the day's build between releases among
  them, named `X.Y.Z-0.nightly.<YYYYMMDD>`. A file that names no channel runs on the channel the app's own version
  came out on — a release on `stable`, an alpha, a beta or a release candidate on `preview`, a nightly on `nightly` —
  so an app installed from a channel keeps taking that channel's updates; the settings' channel shows the one it runs
  on either way, and choosing one writes it into the file.
- **The app asks its channel's feed,** the address Tauri's updater is given at each check. The configuration's
  updater endpoint is the stable feed, and the other two are worked out from it: where it is the repository's own
  GitHub feed, the same file of the channel's pre-release, `desktop-preview` or `desktop-nightly`; where it is an
  update server's (bmo-update's `docs/api.md`, 「Updates」), the same address with the channel `preview` or `nightly` in
  place of `stable`. A change of channel asks the new channel's feed at once, and from then on at the usual times.
- **Each feed names the newest version its channel takes:** the preview feed the newer of the newest preview and the
  newest stable release, the nightly feed the newest of all three (「Where releases are kept」); on an update server the
  channel `preview` includes `stable` and the channel `nightly` both, to the same end.
- **An official build reads the repository's GitHub feeds** (「Where releases are kept」), the configuration's own
  endpoint, as does a build made from the repository by hand; **a test build reads the test update server** its
  release names (「Releases」). The app reads the one feed its build names and falls back to no other, so an official
  app never meets a test build and a test app never leaves the test server.
- **An update is taken only where its version is higher than the running one,** by semver, on every channel. For one
  `X.Y.Z` semver orders its nightlies first, then its alphas, its betas, its release candidates and the release
  itself, and the whole of `X.Y.Z` after every version of the release before it, so:
  - **Onto a channel that takes more** (`stable` to `preview`, `stable` to `nightly`, `preview` to `nightly`), the app
    takes the new channel's newest at once where it stands above the running version.
  - **Onto a channel that takes less never goes back.** The installed version stays until the new channel publishes
    a higher one: from `preview` to `stable`, a `1.1.0-beta.2` stays until `1.1.0` or a later release; from
    `nightly` to `preview`, a `1.2.0-0.nightly.20261201` stays until `1.2.0-alpha.1` or a later preview or release;
    from `nightly` to `stable`, it stays until `1.2.0`. To return to the new channel's version at once, the person
    installs it by hand from the download page.

### Where the settings are set

- **In the console's own settings, in a section of their own that stands only in the app's window.**
  The console reads the settings and changes one at a time through the app's bridge (「The window and
  what the console may call」); in a browser no bridge answers and the section is not there. The
  section's wording and layout are the console's (its `docs/web.md`, 「Settings」).
- **What the bridge hands the console is what the section draws:** the switches this platform offers,
  each with its value, the update channel, the server's address, the version of the app running, as its
  build names it, and why the file cannot be changed, where it cannot. Only the settings the platform offers are handed over, so only those are drawn.
- **Each switch and the channel take effect and are written the moment they are changed;** nothing is
  held unsaved. A change that fails leaves the saved value standing and answers with the reason, which
  the console shows beside the setting.
- **The server is changed as an address entered and sent whole,** checked as the bundled page's is; an
  address refused leaves the server standing and answers with the reason in the person's words, and one
  taken answers with the new address before the app starts again on it (「The server」).
- **The app keeps no settings screen of its own.** Every setting acts while the app runs whether the
  console is shown or not, and each is reached in the console as soon as it loads; starting at sign-in
  is also the tray's check item, the server the tray's 서버 변경 as well, and quitting the tray's. While
  the console cannot be reached the local page offers to try it again, not the settings; the tray's
  서버 변경 still reaches the server.

## Operating the PC

`bmo/pc` reaches the app over a byte stream the built-in agent takes in itself (「The agent as a library」), so no
TCP port is opened. `desktop/control` holds the request and answer it speaks, the boundary each operating system
implements and the rules every system shares; Windows is the one implemented, and another system answers
`unsupported-platform`.

- **One controller to a window.** Others wait their turn and are told who holds it; a controller still for two
  minutes is detached. The windows of the app itself are left out, so no controller reaches what lifts a cut.
- **A window that lies over a whole monitor is listed too,** as `overlay`, though it is a tool window or has no
  title, as a capture tool's choice of region is; one that lets clicks through and the desktop itself are left
  out. It is pictured as that monitor, without the app's own cursors and notices. Once it has gone, the window
  worked before it is chosen again and the answer says so.
- **Windows are read by the app, controls and program starts by [Cua Driver](https://github.com/trycua/cua),** run
  as one child process per controller (the app started with `--control-engine`), so that a cut is the end of a
  process; one more is kept started for whoever next needs one. Each window has one Windows Graphics Capture stream that every controller shares. `open` goes on in an
  open window or browser where one serves the request.
- **A call is answered with the screen as it stands.** The chosen window is read once, for its controls and for
  what an input is judged by, and a call that only lists the windows reads none. The picture is waited for only
  after something was done, an input, an `open` or an `approve`: a moment for it to show, then until it has stood
  200 ms, a second at most. While a watching of pictures alone stands for the controller, that wait is left out,
  since the watching tells what shows. A read is reused while its window
  stands where it was and looks as it did, a text caret aside; a web document's only for 5 seconds and uncovered,
  since a browser behind other windows may stop drawing. An input drops what was read of its window.
- **A place is named by a control's id, its name or a point.** A name, with a role where given, is looked for in
  a read taken when the input's turn comes, which is its check for a person too; the input waits for the name to
  appear, `waitMs` and 5 seconds at most. A field also answers to its label without what it holds, a text the
  window only shows answers only where no control does, and a name several bear is refused. One request names controls
  by id or by name, not both, since a new read numbers them anew. Controls alike in role, name and place are told
  once.
- **An answer tells where its time went** (`took`): each action's milliseconds and whether it used the virtual or
  the real mouse and keyboard, then the list of windows, the read of controls, the wait for the screen and the
  pictures.
- **Some windows are the person's alone,** listed as `elevated` and refused every input with the reason:
  - **One started as administrator:** an elevated program where UAC is on, however high the app or engine runs.
  - **One above the desktop:** its integrity level is higher than that of the desktop shell or of the engine, as
    another account's or the system's program is.
  - **One whose rights cannot be read.** A run-as-administrator program can read this way too.

  With UAC off the person's programs all run high, the desktop shell with them, so their windows are worked. An
  address for a browser that runs above the ordinary level is handed to it by the desktop shell, since the
  driver starts programs below that level.
- **Input goes in from behind,** by UI Automation and window messages, without taking the keyboard or the
  person's cursor, raising a covered window only where one must be seen. No input goes in as touch or pen, which
  drags the person's cursor with it: a click the driver would send so goes as a window message or works the
  button's own action, and what has neither way, a drag among them, takes the real mouse. The app keeps where
  the person's own hand has the cursor, puts a cursor that an input moved back there and notes it; a window that
  did so takes a left click at a point as a window message, where it takes one, while the controller stays
  attached.
- **A wheel takes the real mouse only for a window that fills its monitor** (below). Elsewhere it is posted to
  the innermost window under its place, one message a notch and at most 100 notches an axis in one input, more
  being noted. Where the window shows nothing of it, the smallest part there that UI Automation can scroll is
  scrolled instead, and that way is taken first where the window drops a posted wheel: a WPF or XAML window, and
  a browser behind other windows. A wheel neither way moves, as in a windowed game that reads the real wheel
  alone, is answered `no-effect`.
- **Every input but a move is judged by what the window then shows:** within a second its picture changes, or
  its program's visible windows, menus among them, their titles or the list of windows do. What moves in the
  picture by itself is told apart by watching it before the input, for half a second at most and not at all where
  it stands still. An input that showed nothing is answered `no-effect`, naming its place among the actions, and
  the actions after it are still carried out. Where it cannot be told, as in a picture that moves all over or a
  browser's behind other windows, the answer notes that.
- **The real mouse and keyboard are borrowed** where the engine answers `background_unavailable`, and where an
  input that showed nothing is safe to send twice: a click or drag in a window that reads and shows no web page,
  unless it named a control the engine worked itself, a right click in a web page, and text or a shortcut in a
  window that reports no controls, as a game's does. A click or drag at a point of a window that covers a
  monitor goes to the real mouse from the first, as every `stroke` does, and so does one in a window where a
  press or drag sent from behind showed nothing and the real mouse then took it for that controller, until it
  leaves or the window closes; a web page's right click marks no window. No caller asks for borrowing, and it is
  one controller's at a time.
- **A window that fills its monitor** takes text, shortcuts, a click or drag at a point and a stroke from the real
  mouse and keyboard from the first, and a wheel with them, where it reports no control and shows no web page, or
  does not read. It is one whose frame covers the whole monitor, a maximized window with a title bar apart,
  whatever program it is of. A click there waits 50 ms before and during each press, a drag as long before its
  press and before it moves, and the wheel is turned a notch at a time.
- **Text and shortcuts are typed key by key** where the real keyboard goes to a window that reports no control and
  shows no web page, or does not read, and to one that fills its monitor, since a program that reads the keyboard
  itself never takes them from its message queue. Each character is the keys the window's keyboard layout makes it
  of, sent by scan code (the number pad's by virtual key), held 50 ms and let go as long, with nothing waited for
  to have read it; a line break is Enter and a tab is Tab. A character the layout makes with no such keys goes as
  a Unicode packet, which a program reading keys alone does not get; a shortcut presses a dead key as the key it
  is. Caps Lock and the input method's own script
  are off while text is typed and restored after. Typing stops where the window leaves the front. A long text goes
  in parts of 50 characters, each one borrowing, and a refusal part way says how much went in; a live call's text
  is not parted. In every other window the driver types, and a shortcut the driver answers as inserted but not
  confirmed read is taken as sent.
- **The number pad's keys** are `numpad0` to `numpad9`, `multiply`, `add`, `subtract`, `decimal`, `divide` (each
  of the last five also with `numpad` before it) and `numpadenter`. In any window they go from the real keyboard,
  since the driver knows no name for them.
- **The person's input is held for the one action that borrows,** not waited out. Their moves, wheel and presses
  go nowhere, a release of what was down before the hold passes, and input a program made always passes. Esc
  gives it back at once, and 10 seconds give it back in any case; either ends the action, answered
  `person-active`. The end of the call, a cut or a lock give it back too. The hold begins once no button or key
  of theirs is down and is refused as `person-active` after 5 seconds of that, or where it cannot be set. The
  hooks that hear them are set anew at each hold, and again once the window is in front, ahead of any a program
  set since. A second process of the program lets go of the keys and buttons it holds down where it dies holding
  them. The
  notice is on screen first and says that Esc takes the input back, and stays at least a second. The window is
  brought to the front, the input made and the cursor put back before the hold ends; one that will not come to
  the front is refused as `covered`.
- **The notice stands where the person sees it,** else nothing is borrowed or seen, answered `notice-not-shown`
  with what to ask of the PC's owner. It goes to the monitor of a full-screen window in front, else the
  pointer's, else another, and never to one a program holds to itself, which the system is asked of each. It is
  seen where no window other than this program's lies over it, one the mouse goes through apart. A borrowing's
  notice is asked for again once the window is in front, and is looked at every 200 ms while it stands: out of
  sight, it is put up again, and the action or the live call ends where that cannot be done.
- **The window the person chose comes back in front** once a real input is done, before the hold ends, after
  `open`, and after a window of the program a controller opened or worked put itself forward; one that comes
  forward late is given back as the next call starts. It is the window they had before, or the one they chose
  meanwhile: one they pressed a button on, or that came forward within a second of their press, or of their Alt
  or Windows key, or stood in front as they let go of that key. A window that rose while they typed or moved the
  mouse is not their choice. A menu or popup an input opened is left up to 30 seconds or until they press or
  type. A window brought forward to show the person a check stays.
- **A stroke** holds the main button along 2 to 200 places, `{"kind": "stroke", "points": [{"x", "y"}, …]}`,
  none outside the window. The button comes up however the stroke ends.
- **`front` and `back`** take a window's id and its turn. `front` restores a minimized window, brings it to the
  front under the same hold and notice as a borrowed action and leaves it chosen; it stays there until the
  controller leaves, an input into it not giving the front back, and the person's window then comes back unless
  they have chosen it or another since. `back` sends a window behind
  the others without taking the keyboard, and is refused `person-active` for the window the person chose
  last.
- **A live call** (`live`, on a request of no actions) keeps its connection while the person goes on using the
  PC: the chosen window's turn, a borrowing under the notice and the window in front come first, then pictures
  of the whole monitor, at most two unacknowledged, while the caller sends inputs, `front` and `back`, their
  places in the picture's pixels. Their mouse and keyboard are held only while an act moves the real ones or a
  stroke holds its button, on the terms of a borrowed action. A wheel over a window that fills its monitor is
  the real one, held for like the rest, and its clicks wait as above; any other wheel goes from behind. The
  window it watches stays in front until the call ends, and the person's own comes back then. 10 seconds of one
  hold let go of the button and the call goes on. It ends at Esc during a hold, a cut, a lock, `end`, the
  connection closing, a resident engine leaving for another, or no `seen` or `act` for 5 seconds after the first
  picture and 10 after that. The button comes up, the notice goes and, where the caller is still there, the last
  line answers with the screen as it stands.
  - **It has no time limit:** it lasts until one of those ends it. The silence limit ends a call whose caller
    hangs, which would otherwise keep the person's screen watched with nobody reading it.
  - The notice says the screen is being watched. The monitor of the window
    in front is captured until the controller leaves, without the program's own drawings, and its pictures are
    kept nowhere.
  - A press on a dialog or a menu counts as one on its program's window, the taskbar and the desktop as one
    window, `desktop`; this program's own windows and an elevated program's take none.
  - A press is refused `stale` where the screen around it changed after the picture it was chosen by; a stroke
    that goes on from a held one is not judged so.
  - The window under a press, or in front for typing, is taken beside the chosen one and refused `window-busy`
    where another has it. A check for a person in it ends the call with nothing pressed.
  - A stroke is drawn segment by segment, so a newer one takes the place of the points left. `stop` drops what
    is under way and what waits.
- **A live call of pictures alone** (`live` with `picturesOnly`) sends the same pictures and takes no act. It
  runs beside the controller's other calls: it takes no turn, moves no window, borrows nothing and reads no
  control, and shows the monitor of the chosen window, whatever is in front. A notice of its own says the screen
  is seen, and stands while the watching does; the call is refused `notice-not-shown` where it cannot be put up.
  The controller counts as attached, so the panel names it and cuts it. It ends as the other live call does,
  except that Esc, which takes back only what is borrowed, leaves it, and it answers without the screen.
- **What the window cannot tell:** an input that was taken without showing anything within the second is sent a
  second time where it is borrowed for, a wheel through UI Automation, and is answered `no-effect` where it is
  not, a copy to the clipboard among those.
- **Text for a browser is first set through UI Automation,** where the controller clicked an empty field that is
  no password's: a browser behind other windows drops typed text and may still take a value set that way. It
  counts only where the field's picture then shows it; else the value is taken out again and the text goes the
  roads below. A button is pressed by clicking it: the engine sends a browser's click as a window message, since
  a browser's UI Automation press reports success its page never sees.
- **A browser's current tab is worked over its debugging protocol** where the person turned remote debugging
  on, through one connection every controller shares. Where it is off, the app never turns it on: an address
  opens in a new tab, and only a tab the app opened itself is closed.
- **Each controller has a cursor of its own** with its name, which moves to a place before anything is pressed
  there and passes clicks through. A controller that only looks or chooses has none on the screen: it comes up
  at the place of the first mouse action, goes once it has not moved for 5 seconds and comes back with the next
  one. Over a check's box that waits for the person's yes it stays while the check waits.
- **A check for a person is the person's to answer.** Before every input, before `open` goes elsewhere in a
  window and at every look, the window is read for a web page's "are you a person" box (reCAPTCHA, Turnstile,
  hCaptcha) or picture puzzle, recognised by what its controls are called; a puzzle's words count only inside a
  frame that names reCAPTCHA or hCaptcha. The first input of a call waits for that read, and so does every
  input into a window that shows a web page or may: a browser's, one holding a browser engine's window, or one
  whose last read showed a web document or did not tell. In any other window the inputs after the first follow
  each other while the next read runs beside them, so a check that appears there may take a few more inputs
  before it is seen and stops the rest. After each input the window's thread is waited on for a moment (at most half
  a second), so that it takes one input before the next: a pace, not a proof. On finding one the app brings the
  window forward without the keyboard, moves the cursor onto the box, presses nothing, and answers `check` with
  the whole picture. From then every input into that window, anyone's, is refused with `human-check`.
- **One yes is one press of one box on one page.** It comes from the panel (누르기) or from the room, as the
  `approve` action a supervisor sends naming the person's message (bmo-node's `docs/tools.md`, 「The PC tool」).
  A message answers one check, only one shown before it was sent, and a changed page voids it. The press is the virtual cursor's; where the engine says it cannot reach the box,
  or the picture shows nothing of it at the box itself, the real mouse is borrowed.
- **A picture puzzle, and a box that stands again after its press, are handed to the person** as they stand, and
  that page takes no further yes for ten minutes. Nothing solves a puzzle, disguises the input or the browser,
  or retries past a refusal.
- **What recognition cannot do:** a check whose controls the window does not report, or whose words are none the
  app knows, is not seen.
- **The panel is small and stands in a corner** while a controller is attached, a check waits or is handed
  over, and for two minutes after a cut: a line to each with its name and an unplug button, 연결 해제; 모두
  연결 해제 only where two or more are attached; and 다시 허락 for the cut ones. Unmoved, it takes the first
  bottom corner that covers no window being worked, the primary monitor's right then left, then another
  monitor's, and it steps aside from a place about to be pressed. It follows Windows' light or dark.
- **The person drags it** by any part but a button. The place is kept as a monitor, its nearest corner and the
  distance from it in `%LOCALAPPDATA%\bmo\control\panel.json`, and is used wherever that monitor is there.
- **A tip shows where the pointer rests:** an icon button's name, and on a controller's line that remote
  debugging, once on, reaches the pages the person is signed in to.
- **It is pressed and dragged only by the person's own mouse,** never by input a program made, nor by a touch or
  a pen, which is not told apart from made input; the tray serves those.
- **The tray holds 조작 모두 연결 해제 and 다시 허락** too, the latter lifting every cut; a full-screen program
  does not hide them. A cut is kept in `%LOCALAPPDATA%\bmo\control\cuts.json`, which the app and the engine
  share, and outlives a restart; the app moves a `control-cuts.json` of its configuration folder there once.

### A PC without the app

`bmo/pc` also works a Windows PC with no desktop app on it and nobody signed in to one. What answers is BMO
Specter: `BMO-Specter.exe`, a program with no window that runs the same rules as the app, and
`BMO-Specter-Link.exe`, which carries requests to it. Task Manager, the file properties and the tray show
비모 스펙터 and 비모 스펙터 연결 in Korean, and BMO Specter and BMO Specter Link in every other language.

- **The tool lays both** under `%LOCALAPPDATA%\bmo\control\<version>\`, `current.txt` naming the version in
  use, over the SSH login or the Jake connection (bmo-node's `docs/tools.md`, 「The PC tool」). Nothing is
  installed or switched on by hand.
- **The relay is reached** through an installed agent's port 7575 (docs/architecture.md, 「Carrying a byte
  stream」), which keeps one up for every request, or over the SSH login the node service keeps to the PC
  (bmo-node's `docs/tools.md`, 「The login kept to an ssh node」). There a script of that login listens on a
  loopback port, takes the one caller that names its token and runs the relay with `--serve`, and every request
  goes over that one connection.
- **One pipe a user.** The app or the engine holds the PC's named pipe, open to that user's processes on this
  PC alone, so cursors, turns and borrowing are never split. The app takes it from an engine at its start: the
  engine finishes the calls under way and leaves.
- **The relay starts the engine** where nobody holds the pipe and the relay's own account is at the screen,
  unlocked. A task of the person's that runs once has the desktop shell open it, so that what it opens runs as
  what the person opens does, and it runs at the level of their desktop shell.
- **The reasons it does not** are answered: `signed-out` where nobody is signed in, `other-person` where
  somebody else is at the screen, `locked`, and `engine-not-started` with why. `engine-absent` and
  `engine-outdated` mean nothing was done and the tool lays its version before asking again.
- **The former program is cleared away** by the new one. Once the engine holds the pipe it removes each
  version folder that holds `BMO-PC-Control.exe`, `BMO-PC-Control-Link.exe`, `bmo-control.exe` or
  `bmo-control-relay.exe` and no `BMO-Specter.exe`, leaving the one `current.txt` names and one being laid. A
  program still running from such a folder is ended after 15 minutes. The link removes the copies under its
  former names beside itself, which the tool lays for an agent not yet updated, and, when it starts an
  engine, the start tasks left under the former names. The app's engine clears nothing.
- **A newer version replaces it** once nobody is attached; while somebody is, the engine that runs serves.
- **It ends** after 30 minutes with nobody attached and no panel on screen.
- **Its tray icon stands while the panel does,** with 조작 모두 연결 해제 and 다시 허락 as in the app's tray. It is the
  way to stop the engine by touch or pen. The app's engine adds none of its own.


## While the PC is locked

### What a locked Windows session allows

Locking hands the screen and input to the system's secure desktop. The person's session, its
processes and its network stay as they were.

- **What goes on:** the app and its built-in agent keep running and the agent stays attached. Commands
  run as the person, with their files and network, and may start programs; transfers, byte streams and
  streams back carry on.
- **What stops:** everything that needs the screen or input. A process of the person's cannot read the
  secure desktop, so a screenshot taken by a command fails; keys and pointer movements a command
  injects reach nothing; a window a command opens stands behind the lock, unseen. `bmo/pc` is refused with
  `locked`.
- **What no process of the person's can do:** see or drive the lock screen, or unlock the session.
  The lock screen and the secure attention sequence belong to the system.
- **The remote desktop.** BMO's remote desktop reaches only the machine its own service runs on,
  through that machine's RDP server, and does not reach a machine through Jake, locked or not. A
  remote desktop that shows and drives a locked Windows session needs either a helper running as a
  system service, which captures the secure desktop and injects input from the system account, or
  Windows's own Remote Desktop host, whose logon takes the session over. Both need administrator
  rights to install, which this per-user app does not have, and the app offers neither.
- **Sleep.** Locking does not sleep the PC, but a locked PC left alone is idle, and the power plan
  sleeps it after its idle time; a sleeping PC drops the connection until it wakes. `keepAwake`
  answers that.

### Keeping control while locked

- **On, nothing changes when the session locks:** the agent stays attached and serves all that a locked
  session allows.
- **Off, the moment the session locks the app stops the built-in agent,** with the stop signal its quit
  uses, so the connection closes and everything in flight ends as it does on a lost connection: running
  commands' process trees are ended, transfers fail, streams and streams back close. The hub lists the
  machine as not attached, not as departed, and the state reads as paused while the PC is locked.
- **On unlock the agent starts again at once.** A pause is not a fault, so it leaves the restart pause
  after a panic as it was.
- **Stopping rather than refusing.** Staying attached and refusing each request would need the agent
  library, shared with the installed agent, to carry a lock gate and a refusal the hub and the console
  surface, and would leave a stream already open live; stopping ends every kind of control at once, by
  the path a lost connection already takes.
- **How the lock is read.** The app registers for its own session's change notifications, taking a lock
  and an unlock as they come, and reads at start whether the session is locked, so an app started
  behind a lock starts paused. Switching to another person's account locks the session and counts as a
  lock.
- **A change takes effect at the next lock.** A pairing under way when the session locks goes on, and
  the agent it ends in starts once the session is unlocked.
- **It governs the built-in agent alone.** An installed agent is not the app's and serves while the
  session is locked; where one serves the machine, the built-in agent is held off and the setting has
  nothing to govern.
- **On Linux the app reads no lock,** so the setting is not offered and the agent serves whether the
  session is locked or not.

### Keeping the PC awake

- **On, while the built-in agent serves,** the app asks Windows to keep the system from sleeping for
  idleness, a request any per-user process may make. The display still turns off and the session
  still locks as the power plan says; a sleep the person chooses, a closed lid and the power button
  still sleep it.
- **The request is released** while the agent is paused or held off, when the setting is turned off,
  and when the app quits.
- **Off, the power plan alone decides,** as it does for any program.

## The window's frame

- **The window has no native title bar and no menu bar, on every platform.** The console fills the
  window to its top edge and draws the window's top bar itself, as its own title bar, while it knows
  it runs in the app (its `docs/web.md`, 「The desktop app's window」). Quitting is the tray's, and the
  operating system's own close and quit.
- **Who draws the window's controls differs by platform, and the app says which** in what the bridge
  hands the console (「The window and what the console may call」):
  - **On Windows and Linux the window is undecorated,** and the console draws minimise, maximise or
    restore, and close at its top bar's right end, in its own colours and following its light and dark
    mode. Each asks the window through the bridge. Tauri 2 offers no title bar overlay on these
    platforms, so no native controls stand over the page.
  - **On macOS the title bar is an overlay with its title hidden:** the system's own three buttons
    stand inset at the top left over the console, and the console leaves their room free and draws no
    controls of its own.
- **The console's top bar is the window's drag region.** Pressed and dragged where nothing pressable
  stands, it moves the window, and a double press maximises or restores it, as the system's title bar
  does; the buttons, links and fields in it stay pressable. On a page with no shell of its own the
  console draws a thin bar holding the console's name, the drag region and the controls, so every page
  can be moved and closed.
- **The window is resized from every edge and corner.** An undecorated window keeps the edges Tauri
  gives it for resizing on Windows and Linux, and the macOS overlay keeps the system's own.
- **The local page draws the same bar** for itself, 「BMO」 at its left, the update the app keeps and the controls at
  its right, the controls where the app says the page draws them, since it fills the same frameless window; the
  remote controller's and the all-in-one's pages share the update's script, `ui/update.js`.
- **Closing from the drawn close is the window's close,** so it hides the window, destroys an additional
  one, or quits as `closeToTray` says for the last shown window (「Closing the window」, 「More than one
  window」).

## More than one window

- **The first window stands, additional ones come and go.** The first window, `main`, is the
  controller's: the agent's course, the bundled page and the sign-in run in it, and it is never
  destroyed, only hidden. Additional windows, `window-1`, `window-2`…, open on the console's first page
  and are destroyed when closed; their labels are numbered in the order they were opened and no label
  is ever made twice.
- **The tray's 새 창 opens one.** The console is asked whether it answers before the window is made,
  since a frameless window on a dead address would offer no way out; a console that does not answer and
  a window that cannot be made are each said in a message box, 「새 창을 열지 못했습니다.」, with the
  reason. With no server named the tray shows the first window instead, since the bundled page stands in
  it alone. The window is never made inside the tray's own event handler, which on Windows stops the
  app.
- **The console opens one too,** through the bridge's `new_window`, which runs the same opening as the
  tray's item does (「The window and what the console may call」). Whether the app offers another window is
  `newWindow` in what the bridge answers: true in the remote controller, false in the all-in-one, which
  holds one window.
- **A new window is signed in as the first is:** it shares the app's web storage, so the session the
  first window kept reads there, and one builder makes every window, so each carries the same frame,
  dropped files, downloads, navigation and outside links.
- **Closing follows the last shown window.** An additional window is destroyed while any other window
  stands shown, and the first is hidden; when the closing window is the last shown one, `closeToTray`
  decides, on hiding the first and letting an additional one go with the hidden first keeping the app
  alive, and off quitting the app as the tray's quit does (「Closing the window」).
- **Bringing the app forward shows the window the person means:** the focused one, else the shown first
  window, else the most recently opened shown additional window, else the first window itself. The
  tray's 콘솔 열기 and 서버 변경 run on the first window and show it wherever another stands forward; the
  bundled page's notice of a console that cannot be reached brings the hidden first window out beside a
  shown additional one, so the notice is never left unseen.
- **On Linux the download hook stands on the first window alone,** since its webview shares one web
  context across the windows and a hook held per window would answer one download once per window
  (「Downloads」).
- **The bridge is granted to `main` and `window-*` together** as the app starts, so an additional
  window's console pages call the same commands the first window's do (「The window and what the console
  may call」).

## Dropping files

- **Files dragged onto the window reach the page as they do in a browser.** Both windows, the remote
  controller's and the all-in-one's, turn off Tauri's own drop handler, which on every platform takes
  the drop for its native file event and keeps it from the page; the app listens to no such event, so
  the console's HTML5 drop events receive the files, and a file dropped on a room is attached there.

## Downloads

- **A file the console hands over lands in the person's Downloads folder and is shown there.** Both windows
  take the webview's downloads through Tauri's download hook: a download from one of the console's own pages,
  as the window's navigation keeps to them, goes to the path the webview suggests, or the Downloads folder
  under the suggested name, and once it lands its folder opens with the file selected. A download from
  anywhere else is refused.
- **The remote controller holds the hook on its first window alone on Linux,** where the app's windows
  share one web context and a hook held per window would answer one download once per window; the one
  hook answers every window's download there (「More than one window」).
- **A download that fails is said** in a native message box, 「파일을 내려받지 못했습니다.」.
- **Each step is written to the app's log** in its local data folder: started, finished with the path,
  failed, refused, and a folder that could not be opened. The remote controller's log is `agent.log`, the
  all-in-one's `app.log`.

## The window and what the console may call

- **Navigation stays under the console's address.** Every window of the app goes only to pages of the
  console's origin whose path lies under `consoleUrl`'s, and to the app's own bundled page; a link to
  anywhere else, another path of the console's own host among them, opens in the person's default
  browser. With no server named, the bundled page is the one page the window holds. Another site served beside the console on its host therefore never stands in the window,
  which is what keeps the bridge, granted to the console's origin, to the console's own pages.
- **The bundled page** asks for the server's address (「The server」), says when the console cannot be
  reached, shows the agent's state, and offers to try the console again, open the console's sign-in page
  for the same account or another one, or look again for an installed agent.
- **The console's pages get a narrow bridge, and nothing else.** The bridge is one capability the app
  adds as it starts, scoped to the app's windows, `main` and `window-*`, and to remote pages of the
  configured `consoleUrl`'s origin, its scheme, host and port, so another site, another scheme or port
  and a page in another window are given nothing. The webview names the page asking to the app by its origin alone, so the
  scope cannot be narrower than the origin; the window's navigation keeps it to the console's own
  path. The scope follows the server the settings name, as the app read them at start: the capability
  is built from that address then, a change of server starts the app again so the new scope stands
  alone, and with no server named no remote page is given the bridge at all.
- **The bridge holds seven of the app's commands and the window's own controls:**
  - `settings` reads the settings: each switch the platform offers with its value, `updateChannel`,
    `stable`, `preview` or `nightly`, `consoleUrl`, the server the settings name (null while they name none), why
    the file cannot be changed where it cannot, `windowControls`, `console` where the page draws the
    window's controls and `inset` where the system's stand inset at the top left, and `newWindow`, true
    where the app opens another window on the console's call and false where it holds one window.
  - `change_setting` changes one setting by its key, `setting`: a switch's camelCase key with `on`,
    true or false, `updateChannel` with `value`, `stable`, `preview` or `nightly`, or `consoleUrl` with `value`, the
    address as entered. The app checks it before anything is written: an unknown key and an `on` that
    is not true or false are refused as the call is read; a switch given no `on` or a `value`, the
    channel or the server given no `value` or an `on`, a channel's `value` that is no channel, a server's
    `value` that is no text, and a switch this platform does not offer are refused with the reason; a
    server's address is then read and checked as 「The server」 says. It answers with the settings as
    they now stand, a server taken among them before the app starts again on it.
  - `update` reads the update the window's top bar offers, `{ "version": <version or null> }`, and `install_update`
    installs it now (「Updating quietly」).
  - `desktop_pairing` answers `{pairing}`, the code of the PC's open pairing, a pairing asked where none is open,
    and null where the console could not be asked (「Signing in on the app」).
  - `desktop_session` takes `account`, the id of the account signed in on the window or null where nobody is, and
    answers `{pairing}`: the code the console approves for that account where the app keeps no credential of it,
    else null (「Signing in on the app」).
  - `new_window` opens another window on the console's first page, signed in as the first window is, and
    answers nothing of its own: what it could not open it says in a message box, as the tray's 새 창 does
    (「More than one window」).
  - The window's own commands for its frame: minimise, toggle maximise, close, start dragging, the
    double press's maximise and whether it is maximised. Nothing else of the window, and no other plugin's
    command.
- **Nothing more is given:** no shell, no file, no process, no opener, no other window to drive, and none of
  the bundled page's commands (the status, trying the console again, opening the sign-in page, looking again). A newer command the
  console wants is added to the bridge here and in the console's document together.
- **The console tells the app apart by the bridge alone:** a page that can call `settings` and is
  answered runs in the app's window; anywhere else nothing answers, and the console draws nothing of
  the app. Nothing is guessed from the user agent.
- **The bundled page has a capability of its own,** scoped to the main window and the app's own
  origin: read the status, try the console again, open the console's sign-in page (`sign_in`, with `other` true
  for another account), look again, read the settings for `windowControls` and
  `consoleUrl`, name the server (`set_console`, the address as entered, answered with whether the app
  now starts again on it), read and install the update (`update`, `install_update`), and the same window commands
  for its frame. Naming the server is the bundled
  page's alone among its commands that the console's bridge holds too, through `change_setting`.
- **Pairing hands the page the code alone,** because the Rust side reads the approval itself.
- **The console is checked before it is shown:** the app asks the console's address over HTTPS first,
  and shows the bundled page with the reason when it does not answer.
- **Pages the console shows of the app's own are opened in the app's frame:** the tray's 서버 변경
  opens the bundled page with `?server=change`, which shows the server's form with the address filled.

## Distribution and updates

- **Windows first:** an NSIS installer that installs for the current user alone and needs no
  administrator rights. It is unsigned until an Authenticode certificate exists, which is the owner's
  decision, so Windows SmartScreen warns on first run until then.
- **Linux second:** an AppImage and a deb package. On Linux the app is named BMO Desktop, from the app's Linux
  configuration, so its deb package is `bmo-desktop` and never `bmo`, the name of the server package a person installs
  BMO itself with (bmo-testbed's docs/artifacts.md, 「The package」); the deb conflicts with and replaces the
  desktop app's earlier packages named `bmo`, those below `1.1.0`, so installing it takes their place and leaves the
  server package, `1.1.0` and above, alone. The all-in-one's own package, `bmo-all-in-one`, names neither.
- **The NSIS installer and the deb register the `bmo` scheme,** from the deep-link plugin's
  `plugins.deep-link.desktop.schemes` in the app's Tauri configuration, which the all-in-one's configuration
  removes, the deb through its desktop entry's template, `bundle.linux.deb.desktopTemplate`, which the AppImage
  reads as well (「Opening from a link」).
- **Updates go through Tauri's updater plugin with its signature check, quietly** (「Updating quietly」). The app
  checks its channel's feed (「The update channel」) at start, when the channel changes, when its hub announces a
  release, and at the waits below, and installs an update only once its signature verifies against the public key
  built into the app.
- **The hub tells an attached app of a release at once.** The hub reads the remote controller's feed of each
  channel every minute, the official GitHub ones unless its `JAKE_DESKTOP_FEEDS` names others (hub.env.example),
  and sends each new version one names to every attached built-in agent as a `release` frame (docs/protocol.md,
  「Release notices」), which the agent's hello asks for. The app then checks its own channel's feed at once, and the
  download starts within a minute of the release. A hub that starts announces nothing already published, and a
  release the app missed while not attached is found by the check it makes when the agent attaches again.
- **Five-minute checks stand in while no hub can tell the app.** While its built-in agent is attached, the app
  checks its feed by itself only every six hours, in case the hub's watch fails. While the agent is not attached,
  the all-in-one always, the app checks every five minutes, and every change of the agent's link checks at once.
  Each check is one read of the feed's small JSON file, and an update already kept is not downloaded again. Checks
  that fail in a row, the feed unreachable or the download or its signature failing, double the wait before the next
  from five minutes up to six hours, attached or not, so a broken release is not downloaded every five minutes; the
  first check that succeeds brings the wait back. A feed that answers with no release, as GitHub's does until a
  release is published there, is no failure: the app logs it once and asks again at the usual wait, so the first
  release is noticed as soon as any other.
- **The update key is the set maintainer's,** and its private half never stands in a repository of the set. Its
  public key is written into the updater's `pubkey` in the app's Tauri configuration, and the bundle makes updater
  artifacts, which a release build signs with the private key; a build that is handed no key fails rather than ship
  an unsigned update. An app built from a configuration with no updater entry checks for none.
- **The feeds are the repository's GitHub releases** (「Releases」): the configuration's own endpoint is the
  stable feed, `https://github.com/ahas/jake/releases/latest/download/latest.json`, which every official build
  reads. A test build reads the test update server (bmo-update) instead, whose address its release lays over the
  configuration's on the build's command line, so no server's address stands in the repository: the endpoint
  `<public address>/updates/<product>/stable/{{target}}/{{arch}}/{{current_version}}?bundleType={{bundle_type}}`,
  which asks the server for its own product's update on its channel, for its platform, its architecture and the
  format it was installed from. The feeds and the installers are the same for every person; only the server each
  app connects to differs.
- **A build** runs `cargo tauri build` inside the `desktop` folder. The NSIS installer is built on
  main-host as well as on a Windows machine: cross-compiled for `x86_64-pc-windows-gnu` with
  `cargo-zigbuild` as the CLI's runner and `--bundles nsis`, which needs `nsis` and the mingw-w64
  binutils and C compiler for the app's Windows resources. The AppImage and the deb are built on a
  Linux machine with WebKitGTK.

## Updating quietly

The app updates itself with no prompt and no installer's progress. As soon as a new version is downloaded and checked,
the window's top bar offers it, and pressing it installs it at once; left alone, it is installed at a quiet moment and
the person meets the new version the next time they look, and the tray says so.

- **It is checked and downloaded in the background,** at the checks 「Distribution and updates」 gives, the hub's
  announcement of a release among them. At each check an update above the running version is
  downloaded at once, its signature checked against the public key built into the app, and kept in the app's local
  data folder until it is installed; a newer update found meanwhile replaces it, and one whose signature does not
  verify is thrown away and asked for again at the next check.
- **The window's top bar offers it at once,** as the DAQS Uploader does: once an update is kept, the page in the
  window, the console or the bundled page, draws 업데이트 있음 before the window's controls, its tooltip
  `<version> 버전을 설치하고 앱을 다시 시작합니다.` It reads the `update` command every few seconds and whenever the
  window is brought to the front, which answers the version kept, or null while nothing is kept, in a build that
  leaves its updates to the system, and in the all-in-one while its first run's work is under way. Pressed, it turns
  to 업데이트하는 중 and calls `install_update`: the app answers, stops what it runs, the built-in agent or the set,
  installs the update and starts again on it with its window shown, whatever the window was at the press. With nothing
  kept the command refuses with 설치할 업데이트가 없습니다., the all-in-one also while its first run's work is under way,
  and the button shows what the app keeps again; an install the app drops, its kept file no longer verifying, leaves
  nothing kept, and the button goes rather than stay on 업데이트하는 중.
- **Left unpressed, it is installed at a quiet moment:** when the person quits the app, or once the app has stood idle at two looks a
  minute apart, which for the remote controller is no window shown, no pairing open, nothing the built-in agent
  carries (no command, transfer or stream through the hub) and no controller attached to the PC, and for the all-in-one no window shown and nothing it is
  installing. Only then is what the app runs stopped, the built-in agent or the set, before the installer starts.
- **Windows installs it in Tauri's quiet mode,** the NSIS installer run with `/S`, which shows nothing; installed
  at an idle moment or at the person's press the installer starts the app again on the new version, and installed at
  a quit it does not.
- **A Linux AppImage replaces itself in place,** the new file written over the running one, which the updater keeps
  aside and puts back if the write fails, and the app then starts itself again on it, or ends where it was quitting.
- **A deb package is left to the system.** An app installed from the deb installs nothing itself, since replacing a
  system package asks for an administrator's password: it logs the version it found once, and the person updates it
  with their package manager or from the download page. An app whose build names no installer format of its own,
  one run from a build folder among them, does the same.
- **It comes back as it was.** Before it installs, the app writes what it is doing beside the kept update: the version
  it replaces, the version it installs, and whether its window was hidden or the person pressed the update; started
  again on the new version, the app reads it and opens no window after a quiet install, as it would started in the
  tray, or opens its window after a press, and in either case it takes no link its first start's arguments carried
  again, and its tray's menu opens with a line that cannot be
  pressed, 「업데이트됨 · v<version>」, in the system's language among the four the app speaks: Korean, English
  (`Updated · v<version>`), Japanese (`アップデート済み · v<version>`) and Simplified Chinese
  (`已更新 · v<version>`), English for any other. The line stands until the app quits.
- **A failed install loses nothing.** An install that does not start leaves the running app as it was: the app starts
  itself again on the version it ran, the built-in agent or the set with it, says so in its log, and the next check
  finds the update again and tries once more. An app that starts on the old version though its record names a new
  one says the same in its log.

## Releases

A release is one version of the desktop apps, the remote controller and the all-in-one (docs/all-in-one.md), built
from one commit for every platform at once and signed for the updater. Releases are made by the set's maintainer, as
bmo-chat's `docs/conventions.md` 「Versions」 states, with means no repository of the set carries; this repository
holds the apps, their build configuration and the layout below, which every reader of a release builds against. A
release is of one of two kinds:

- **An official release** is published as a GitHub release of the repository `ahas/jake`, where every official
  app's updater, the console's download page and the project's site read it. A private repository's releases
  answer 404 to everyone but its members, so official releases are published once `ahas/jake` is public, which it
  becomes at the set's `1.0.0`.
- **A test release** is published to the test update server alone, bmo-update at the project's
  `https://bmo.ahas.io/updates/`, and its apps are built to ask that server and nothing else (「Distribution and
  updates」). It is how a build is tried before it is released; no official app, no download page and no site ever
  names it.

Either goes out on one of three channels, by the kind of its version (bmo-chat's `docs/conventions.md`, 「Versions」):

- **`stable`** carries the stable releases, `X.Y.Z`, and is what the app takes unless its setting says otherwise.
- **`preview`** carries the alphas, betas and release candidates, `X.Y.Z-alpha.<N>`, `X.Y.Z-beta.<N>` and
  `X.Y.Z-rc.<N>`.
- **`nightly`** carries the day's build between releases, `X.Y.Z-0.nightly.<YYYYMMDD>`, with `.<n>` counting from 2
  for a second nightly the same day, as `1.1.0-0.nightly.20261124.2`, so each stands above the one before it. `X.Y.Z`
  is the version main leads to and the day is the one it was built in the platform's time zone, `Asia/Seoul`. A
  nightly named in the earlier form, `X.Y.Z-nightly.<YYYYMMDD>[.<n>]`, is ordered as the same day's nightly of the
  present form wherever what is published is compared.

Every version is the set's, read off its git tags (bmo-chat's `docs/conventions.md`, 「Versions」): the apps' Tauri
configurations name a placeholder that never moves and is the same in every app's, and the version of each release,
whatever its kind, is laid over it on the Tauri CLI's command line of its build alone and handed to the build as
`BMO_VERSION`, which the app compiles in for its built-in agent's hello, and is never written into the repository. The all-in-one is built from the same crate with its feature `all-in-one` and
its configuration `tauri.all-in-one.conf.json` laid over the crate's own (docs/all-in-one.md, 「The crate」).

The two kinds are counted apart: an official version is compared with what GitHub holds and a test version with what
the test update server holds, and on each a version not higher than the newest of its own channel, nor for a preview
or a nightly than the newest stable release, is never published.

### Where releases are kept

- **Official releases on GitHub, in the layout below.** It is what every official app's updater reads, what the
  console's download page and the project's site read, and what an app built from the repository by hand reads.
- **Each stable version is a release of its own,** tagged `desktop-v<version>` (`desktop-v1.0.0`) at the
  commit it was built from and marked the repository's latest release. Its assets are each app's Windows
  installer, AppImage and deb, each beside its updater signature (`<file>.sig`), each app's stable feed,
  `latest.json` for the remote controller and `all-in-one-latest.json` for the all-in-one, and the read
  `release.json`. A published version is never written again but for its `release.json` (below): the updater
  installs only a version higher than the running one, so a fix ships as a new version.
- **A stable version is withdrawn by deleting its release or by publishing a higher one.** Deleting the latest
  release makes the stable release before it the latest again, whose feeds then name that version; an app that
  already took the withdrawn version keeps it, since the updater never goes back, until a higher version is
  published.
- **Every preview is the one pre-release tagged `desktop-preview`, and every nightly the one tagged
  `desktop-nightly`,** whose assets each version of its channel replaces: its installers and their signatures, the
  channel's feeds of the same two names and the version's own read `release.json`, holding that version alone. Its
  title names the version and its notes the commit it was built from; the tag stays where the pre-release was first
  made. A preview or a nightly is withdrawn by publishing a higher one.
- **The repository's latest release is always the desktop app's newest stable one,** since a pre-release
  is never the latest and a stable release is published as the latest. The repository makes no other
  release that is not a pre-release, so `releases/latest` names the desktop app's.
- **Each app has an updater feed on each channel,** in the form Tauri's updater reads, the file its configuration's
  updater endpoint names: on the latest release for `stable`, on the preview pre-release for `preview` and on the
  nightly pre-release for `nightly`. Each names the newest version its channel takes: the stable feed the newest
  stable release; the preview feed the newer of the newest preview and the newest stable release; the nightly feed
  the newest of all three. A version is therefore also written into the feeds of every channel that takes it where it
  stands above what they name, a stable release into the preview and nightly pre-releases' feeds and a preview into
  the nightly one's, the pre-release made to hold them where it does not stand yet; a version that stands below
  what a feed names leaves that feed as it is.
- **An installer is published under Tauri's name for it with the product's spaces as dashes,** since GitHub
  rewrites the spaces of an asset's name: `BMO_1.0.0_amd64.AppImage` and `BMO-All-in-One_1.0.0_amd64.AppImage`.
- **A feed names every installer of its app the updater may take,** each with its signature and its address:
  the NSIS installer under `windows-x86_64-nsis` and `windows-x86_64`, the AppImage under
  `linux-x86_64-appimage` and `linux-x86_64`, and the deb under `linux-x86_64-deb`. An app installed
  from the deb looks for the deb's key first, so it is never handed an AppImage.
- **Test releases on the test update server.** Each app is a product of the update server's (bmo-update's
  `docs/design.md`): the remote controller `bmo-desktop` and the all-in-one `bmo-all-in-one`, each with the channels
  `stable`, `preview`, including `stable`, and `nightly`, including `preview` and `stable`, and the remote controller
  naming the all-in-one its companion `allInOne`. Every version of each is a release on its channel holding its
  Windows installer, AppImage and deb, each with its updater signature, in that order, so the NSIS installer and the
  AppImage are the defaults of their platforms. A published version is never written again, and one that must not be
  installed any more is withdrawn on the update server, which then offers no app it.
- **A served folder for the builds up to 0.2.1,** whose updater reads the owner's server's feed rather than GitHub's:
  the `desktop` folder of the hub's `JAKE_PUBLISH_DIR`, served at its `JAKE_AGENT_DOWNLOAD_URL` followed by
  `desktop/`. It holds `release.json` and the stable feeds at its top, each stable version in a folder of its own named
  by the bare version, and each preview under `preview/` and each nightly under `nightly/` with their channel's own
  feeds, the seven newest nightlies kept, every read naming the folder's own copies at its served address.

### The read the console uses

The console builds its download page against this contract alone, and the project's site its download
section.

- **Both read `https://github.com/ahas/jake/releases/latest/download/release.json`,** the latest stable
  release's `release.json`: the console at the address its `DESKTOP_RELEASE_URL` names, which a deployment sets to
  it, and the site at build time. GitHub answers the address with a redirect to the file, and sends no CORS header,
  so it is read by a server or a build, never by a page in a browser. While the repository is private it answers
  404, which reads as no release published.
- **Before the first stable release, a reader that wants the newest preview reads the release list.** GitHub's
  latest-release address never names a pre-release, so it answers 404 until a stable version is published. A
  server-side reader then asks GitHub's REST API for the repository's releases,
  `https://api.github.com/repos/ahas/jake/releases`, newest first, takes the newest one that is no draft, is marked
  pre-release and carries a `release.json` asset, and reads that asset: the pre-release's own `release.json`, whose
  top level is that version's object (below). The console reads it this way, says the build it offers is a preview,
  and keeps the answer a few minutes, since GitHub limits how often an unsigned-in reader may ask.
- **The test update server answers the same contract** at `<update server>/products/bmo-desktop/download`
  (bmo-update's `docs/api.md`, 「Download read」), worked out from what is live there, for a reader that wants the
  test builds.
- **Either is a JSON object whose top level always describes the current stable version.**
- **The object holds:** `version`, the bare semantic version; `date`, when it was published, as an
  RFC 3339 UTC timestamp; `files`, one entry per installer of the remote controller; `allInOne`, an object
  whose `files` holds the all-in-one's installers in the same form; `preview`, the newest alpha, beta or release
  candidate as an object of the same `version`, `date`, `files` and `allInOne`, present while it stands above the
  stable version at the top level; and `nightly`, the newest nightly as an object of the same form, absent until the
  first nightly is published. A preview or a nightly replaces its own field of the latest stable release's read, so
  that read always names every channel's newest; a stable release keeps the `nightly` it finds and the `preview` that
  stands above it, and drops a `preview` it reaches. The pre-release's own `release.json` holds its version's object
  alone.
- **Each entry of `files` holds:** `platform`, `windows` or `linux`; `arch`, `x86_64`; `format`,
  `nsis`, `appimage` or `deb`; `file`, the file's name; `size`, its length in bytes; `sha256`, its
  SHA-256 digest in lowercase hex; and `url`, the absolute address it downloads from.
- **The download route is each entry's `url`:** the asset of its version's release,
  `https://github.com/ahas/jake/releases/download/<tag>/<file>`, in GitHub's read, and the update server's address of
  the file's bytes in the update server's, so a link to it downloads the installer and a stable version's link
  never changes once published.
- **No release yet reads as not found:** until the first stable release is published the address answers
  404; the console then offers the newest preview where one stands (above), and the site and a console that finds
  none show that the app is not yet available. The read stands on the latest stable
  release, so its top level is always there once the read is.
- **A field may be added and none is removed or renamed,** so a console built against this contract
  reads every later release.
- **The Authenticode signature is no part of a release:** the installer stays unsigned for Windows until
  the owner provides a certificate (「Distribution and updates」).
