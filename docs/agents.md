# Agents

AI agents such as Claude Code and OpenCode can use the app's tools to look after
your PC: sort a messy Downloads folder, find big or duplicate files, check your
code projects, report on the system, and, if you allow it, run a command. They
look freely, but **nothing changes until you press Allow**, and most changes can
be undone.

Everything stays on your PC. The app adds no AI service and uploads nothing.
The agent you use talks to its own model provider as it always does, and it can
reach your files only through the app's tools, inside the folders you chose.

The design is described in [agents/](agents/architecture.md).

## Ways in

| Way | Status |
|---|---|
| **Connect Claude Code or OpenCode** in *Agents > Agent settings > Connections*. One click adds the app's tools to the program you already use, with a key (token) for that program only. | Available |
| **Any MCP client in a terminal** with the address and token from *Agent settings > Connection > Show connection details*. | Available |
| **Chat inside the app**: start Claude Code, OpenCode or a local model and watch what it does. | Coming |
| **A local model through Ollama**, with no cloud at all. | Coming |
| **Saved tasks** on a schedule or when a folder changes, such as "sort Downloads every evening". | Coming |

After connecting, start Claude Code or OpenCode as usual and ask, for example:
*"Sort my Downloads folder by type"* or *"Which of my projects have uncommitted
changes?"*. The app's tools show up in the program under the name `utility`.

## Folders

Agents see only the folders listed in *Agent settings > Folders*. At first these
are **Downloads, Desktop and Documents**, found where Windows keeps them, also
when OneDrive has moved them. You can add others, such as a `repos` folder, by
typing the full path. Each folder is either:

- **Read**: agents may list, search and read in it, but never change anything.
- **Read and write**: agents may also propose changes there, which you still
  have to allow.

New folders start as Read. If you remove every folder, agents can't see any
files; the defaults are not added back.

Some places stay closed even inside an allowed folder: keys and passwords
(`.ssh`, `.gnupg`, `.aws`, `.azure`, `.kube`, password databases such as
`*.kdbx`, `.env` secret files), the settings of AI tools (`.claude`, `.codex`,
OpenCode's config), browser profiles, `AppData`, Windows and Program Files, and the
app's own data. Links and junctions that lead out of a folder are refused. The
root of the Windows drive can't be a folder for agents.

**OneDrive.** Agents may list, move and rename files in OneDrive folders, but
nothing is ever downloaded for them. A file that exists only online is skipped
when an agent wants to read it, and items are never moved out of OneDrive
(Windows would download them first).

## What agents can do

They **look**, and that runs at once:

- list, search and read files (text only, the first 64 KB by default), find the
  largest files and duplicates;
- find code projects, see their git state and manifests, and look up newer
  versions of their dependencies on npm and crates.io (the only time a tool goes
  online, and only package names are sent);
- read the system: an overview, startup entries, services, processes, what the
  cleaner would free, which debloat tweaks are in effect, disk health;
- see which folders they may use, and what became of their earlier plans.

They **propose changes**, and nothing happens until you allow them:

- make folders, move and rename files and folders (a move never overwrites
  anything: a free name is chosen), sort a folder by type, date or extension;
- move files to the Recycle Bin (never deleted for good; you restore them from
  the Recycle Bin);
- run a project's own check, such as `cargo test` or `npm run build`;
- run one PowerShell command in an allowed folder, shown to you word for word.
  It runs with your normal rights (never as administrator), with a time limit
  (2 minutes unless the agent asks for more, at most 30) and its output cut to
  a reasonable size.

- change the system the way the app's own pages do:
  - enable or disable a startup program (machine-wide ones need administrator
    rights);
  - change a service's start type and start, stop or restart it (always with
    administrator rights). The original start type is saved in the same
    backup the Services page uses, so its *Revert* works too. Services
    Windows needs to run safely are never touched;
  - clean cleaner categories into the app's quarantine, where files stay for
    30 days (Windows folders need administrator rights). The Recycle Bin is
    never emptied by an agent;
  - apply debloat tweaks, backed up first. Removing a bundled app can't be
    undone (it comes back from the Microsoft Store), and the dialog says so;
  - switch the power plan (not while you have a plan pinned on the Power
    page; unpin it there first);
  - create a restore point (administrator rights).

  Each step checks again, just before it runs, that what it changes is still
  as it was when you allowed it, and stops with *"changed since you approved
  it"* otherwise.

Never offered to agents: driver updates, ending processes or changing their
priority, display colours, overlay and widget settings, removing power plans,
emptying the Recycle Bin.

## Approving

When an agent that is waiting for an answer proposes a change while the app is
in front, a dialog opens over whatever page you are on. If the app is in the
background or in the tray, a Windows notification says *"An agent wants to: …"*
(if desktop notifications are on in Settings).

The dialog shows who asks, a one-line summary, and **every step**: what it does,
how risky it is, and whether it can be undone. Risky steps (commands, steps that
need administrator rights, steps that can't be undone) are marked in red with
the reason in words.

- **Deny** has the focus, so a stray Enter never allows anything. You can give a
  reason; the agent is told it.
- **Allow** carries out exactly the plan you saw. If anything it touches changed
  in the meantime, it stops with *"changed since you approved it"*.
- A plan that runs a **command** asks a second time and shows the exact command
  first.
- A plan that needs **administrator rights** says *"Allow (admin prompt)"*. On
  Allow, Windows shows one UAC prompt for the whole plan, and the app keeps
  running.
- **Escape or closing** the dialog decides nothing: the plan stays in *Pending*.

The agent waits up to 10 minutes for your answer (*Agent settings > MCP server*,
1 to 60 minutes). After that it is told the plan is still pending, and you can
decide later on the **Pending** page. Plans from background work never pop up;
they wait in Pending. A plan nobody decides **expires after 24 hours**.

## History and Undo

**History** lists what agents asked for and what became of each plan, with every
step: done, failed, undone, not run, or *unsure*.

- **Undo** puts things back, for a whole plan or one step: moved files go back,
  renamed ones get their old name, and new folders are removed if they are
  still empty. Undo first checks that the item is still as the step left it, and
  refuses if something changed it since.
- Files sent to the **Recycle Bin** are restored from the Recycle Bin itself, as
  usual; the app's Undo doesn't do that, so those steps are marked as not
  undoable (and as risky) before you allow them.
- System changes are undone from the app's own backups: a startup entry is
  switched back, a service gets its old start type or state, cleaned files
  come back from the quarantine, a debloat tweak is reverted, the previous
  power plan is made active again. A service restart, a removed app and a
  restore point can't be undone. Undoing a step that needed administrator
  rights asks for them again.
- Commands and project checks can't be undone.
- **Unsure** means the app was closed while that step ran. Check that item by
  hand; it is never undone automatically.

## Privacy and safety

- Plans, the history of tool calls and their output are kept only on this PC,
  in the app's data folder, for 30 days.
- The app's tools send nothing anywhere, except the dependency-version lookups
  for project checks.
- The connection only accepts programs on this PC (`127.0.0.1`), and every
  request needs the token. Web pages can't use it. The token file can be read
  only by your Windows account.
- Each connected program has its own token. Disconnecting it, or *Rotate token*
  for the shared one, stops the old token at once.
- Every change, who asked for it (Claude Code, OpenCode, another MCP program)
  and who decided, is written to the audit log (*Utility > Audit log*).
- Agents can never allow their own plans: Allow, Deny and Undo exist only in the
  app's window.

## Troubleshooting

**The agent says the `utility` tools are missing or can't connect.**
Check *Agent settings > MCP server*: the switch must be on and the status should
say *Running on port …*. Then restart the agent program, which reads its
settings only when it starts.

**"Connected to an old address" / the server runs on another port.**
If the port you set was taken by another program, the server takes the next free
one. Programs connected in *Connections* are moved to the new address
automatically. A client you set up yourself needs the new address shown in the
Connections card. You can also choose another port in *MCP server*.

**OpenCode's config could not be changed.**
The app edits only its own entry and leaves the rest of `opencode.json` as it was.
If the file isn't valid JSON(C), the app doesn't touch it and says so. Your
original is kept once as `opencode.json.before-utility`.

**A folder could not be added.**
Settings shows why, for example a system or secret folder, a link, a network
drive, or a folder inside another allowed one.

**The app runs as administrator.**
Commands from agents never run with administrator rights, so `run_command`
refuses while the app itself runs elevated. *(Placeholder: the behaviour of
in-app runs while the app is elevated is decided in a later task.)*

**I want to stop all of it.**
Turn off *MCP server* in Agent settings. Connected programs then can't reach the
app until you turn it on again.
