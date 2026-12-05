# DILIH for testers

Thanks for testing. This package is DILIH's layer (`dilih.exe`) and its launcher. No game files are included
(bring your own copy) and no NVIDIA files: for DLSS, download NVIDIA's Streamline SDK
(`streamline-sdk-v2.14.16.zip` from <https://github.com/NVIDIA-RTX/Streamline/releases>), unpack it and choose its
`bin\x64` folder as "Streamline folder" in the launcher. `BUILD.txt` names the build. Please give its name
in every report.

## Setup

1. Unzip the folder anywhere, but not inside Program Files.
2. Start `DILIH-Launcher.exe`. Windows may warn because it is not signed: "More info" > "Run anyway". On the
   first start, choose your game folder.
3. When it starts, the launcher puts this package's settings in place once (`package.ini`): **Ray tracing:
   RTX On** (native ray tracing), **Log: Full**, **Window: Fullscreen borderless**, and the layer's low-VRAM
   profile on `auto` (any `DILIH_LOW_VRAM` line in "Further switches" is removed). The resolution is the
   launcher's default, **1440p** (the 1080p class on small cards). You can change any of them in the
   launcher later.
4. The first start translates the shaders (a few minutes, once), and the first session stutters while
   pipelines compile.

## What to send back

- **The log** of the run: click **Logs** in the launcher, or open `%LOCALAPPDATA%\dilih\logs`. The newest
  `dilih-YYYYMMDD-HHMMSS.log` is the last run (the launcher keeps 8). Zip it if it is large. Its first line
  lists your card and every setting the run used.
- **Your settings**: `%LOCALAPPDATA%\dilih\launcher.ini`, and anything you typed in "Further switches".
- **Your PC**: the card and how much memory it has, RAM, Windows version, and the NVIDIA or AMD driver version.
- **What happened**: where in the game you were, the frame rate you saw, and roughly how many minutes into
  the run it slowed down or broke. A screenshot helps for picture problems.

With "Log: Full" the log records the card's memory every 10 seconds (`VRAM census` lines). If the card runs
out of memory, it also writes a `VRAM likely cause` warning saying what filled it. You don't need to read the
log; just send it.

## Things to try (one change per run, about 5 minutes in the same place)

- **Ray tracing on and off**: in the launcher, set Ray tracing to **RTX On** (native ray tracing, the one we
  are testing) or **RTX Off** (the lightest).
- **A tighter memory profile**: if RTX On falls to a few fps, add this line under "Further switches":
  `DILIH_LOW_VRAM=tight`, then play the same spot again. It uses smaller ray-tracing structures and texture
  pools. To go back, delete the line (the default is `auto`, chosen from your card's memory). Only use
  `DILIH_LOW_VRAM=0` (profile off) if we ask, to compare.
- Tell us which runs were which. Each log's first line also records it.

## Known issues

- **This package starts with ray tracing off (RTX Off).** Please play one session like that first, then switch
  RAY TRACING to RTX On in the launcher and play a second session, and send both logs: that tells us how your
  card's memory holds up with ray tracing.
- **Native ray tracing was much too dark until this build.** It is fixed here; if a scene still looks very dark
  with RTX On, a screenshot helps.
- **Arms can look black** (the arm hair is drawn far too thick) when the game switches to its idle camera with
  black bars at the top and bottom. Known, being fixed.
- **Indoors is not finished:** thin blue lines along floor and wall edges, a few bright sparkling pixels,
  rooms a little dark and windows too bright from inside.
- **The picture blurs while you move** the camera, sharp again when you stop. Known, being fixed; if the game's
  own settings have a motion blur option, turning it off may help.
- **RTX On can fall to 2-3 fps** on some PCs, mostly cards with less than 10-12 GB of memory. This happens when
  the card runs out of memory and Windows moves the overflow into system RAM. This package is mainly here to
  find out why: please send the log of such a run, then try `DILIH_LOW_VRAM=tight`, and then RTX Off.
- With ray tracing on, the game uses about 30 GB of RAM plus page file. Keep 20 GB or more free on the system
  drive and let Windows manage the page file size.
- **Cards without mesh shaders** (GTX 10 series, GTX 16 series on old drivers, RX 5000, Vega) drew no world
  before this build. Now the layer draws it another way (its "mesh fallback", on by itself on such a card; the
  launcher says when your card is one). This has not been run on such a card yet: expect it to be slow, and
  please send the log and a screenshot whatever you see. To try the same path on a newer card, add
  `MESH_FALLBACK=1` under "Further switches" (the picture should not change; it gets slower).
- **6 GB cards** get a stricter memory profile ("minimal": fewer textures on the card, the largest ones a level
  softer). Ray tracing does not fit such a card: leave RAY TRACING on RTX Off. Not yet run on a 6 GB card either:
  the log is what we need.
- DLSS Frame Generation needs an RTX 40 card or newer, and it takes 1.5-2 GB of the card's memory. Turn it off
  while testing ray tracing on a small card.
