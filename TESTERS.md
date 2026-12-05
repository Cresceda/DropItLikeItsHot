# DILIH for testers

Thanks for testing. This package is DILIH (`dilih.exe`) and its launcher. No game files are included (bring
your own copy) and no NVIDIA files (DLSS needs one download from NVIDIA, see step 4). `BUILD.txt` names the
build. Please give its name in every report.

## Setup

1. Unzip the folder anywhere, but not inside Program Files.
2. Start `DILIH-Launcher.exe`. Windows may warn because it is not signed: "More info" > "Run anyway".
3. **Step 1 of 3, the game:** choose the folder of your own copy of the game (the folder with its `.exe`).
4. **Step 2 of 3, this PC:** the launcher shows what it found: your card and its memory, whether it has
   ray-tracing hardware, RAM, monitor. On an NVIDIA RTX card it asks for NVIDIA's DLSS files once: download
   `streamline-sdk-v2.14.16.zip` from <https://github.com/NVIDIA-RTX/Streamline/releases>, unpack it, press
   **Set up** and choose the unpacked folder. You can skip this (the game then uses its own upscaling).
5. **Step 3 of 3, a starting point:** the one marked "Chosen for this PC" is already picked. All three give a
   1440p picture in a borderless window, DLSS Quality with Ray Reconstruction (RTX cards) and frame generation
   off; they differ in ray tracing and in the console version (Series X: full detail; Series S: lighter).
   This package turns **ray tracing on** once whatever the card (except 6 GB cards), and the log on Full
   (`package.ini`): that is what we are testing.
6. **Play.** The home page says what the start will use, and under it anything that is wrong on your PC
   ("Problem:", in orange) or worth knowing ("Note:"). The first start translates the shaders (a few minutes,
   once), and the first session stutters while pipelines compile.

In the game: **F3** puts the stats on the screen (press again for the full view, again to hide), **F1** opens
DILIH's menu. Orange there always means a problem; anything else is information.

## What to send back

- **A report bundle**, the easiest: in the game press F1, go to TOOLS, "WRITE REPORT BUNDLE". It puts a zip on the
  Desktop with the log, your settings and a summary of your PC.
- Or **the log** of the run: click **Logs** in the launcher, or open `%LOCALAPPDATA%\dilih\logs`. The newest
  `dilih-YYYYMMDD-HHMMSS.log` is the last run (the launcher keeps 8). Zip it if it is large. Its first line
  lists your card and every setting the run used. With it, **your settings**: `%LOCALAPPDATA%\dilih\launcher.ini`.
- **A screenshot with the full stats on** (F3 twice) from the place where it runs badly: it carries the frame
  time, the stutter figures (1% low, worst frame), what limits the frame rate (the card or the CPU) and what
  was on.
- **What happened**: where in the game you were, and roughly how many minutes into the run it slowed down or
  broke.

With "Log: Full" the log records the card's memory every 10 seconds (`VRAM census` lines). If the card runs
out of memory, it also writes a `VRAM likely cause` warning saying what filled it. You don't need to read the
log; just send it.

## Things to try (one change per run, about 5 minutes in the same place)

- **Ray tracing on and off**: on the launcher's home page, "Turn ray tracing off" (or "Change settings" and
  the "Ray tracing off" starting point, the lightest); "Change settings" turns it on again.
- **A tighter memory profile**: if ray tracing falls to a few fps, open Advanced, "For testing", and add this
  line under "Extra switches": `DILIH_LOW_VRAM=tight`, then play the same spot again. It uses smaller
  ray-tracing structures and texture pools. To go back, delete the line (the default is `auto`, chosen from
  your card's memory). Only use `DILIH_LOW_VRAM=0` (profile off) if we ask, to compare.
- Tell us which runs were which. Each log's first line also records it.

## Known issues

- **Ray tracing can fall to a few fps** on some PCs. If it does, please send that run's report, then turn ray
  tracing off on the launcher's home page, play the same place again and send that one too: the pair tells us
  how your card's memory holds up.
- **Native ray tracing was much too dark until this build.** It is fixed here; if a scene still looks very dark
  with ray tracing on, a screenshot helps.
- **Arms can look black** (the arm hair is drawn far too thick) when the game switches to its idle camera with
  black bars at the top and bottom. Known, being fixed.
- **Indoors is not finished:** thin blue lines along floor and wall edges, a few bright sparkling pixels,
  rooms a little dark and windows too bright from inside.
- **The picture blurs while you move** the camera, sharp again when you stop. Known, being fixed; if the game's
  own settings have a motion blur option, turning it off may help.
- **Ray tracing on can fall to 2-3 fps** on some PCs, mostly cards with less than 10-12 GB of memory. This happens when
  the card runs out of memory and Windows moves the overflow into system RAM. This package is mainly here to
  find out why: please send the log of such a run, then try `DILIH_LOW_VRAM=tight`, and then ray tracing off.
- With ray tracing on, the game uses about 30 GB of RAM plus page file. Keep 20 GB or more free on the system
  drive and let Windows manage the page file size.
- **Cards without mesh shaders** (GTX 10 series, GTX 16 series on old drivers, RX 5000, Vega) drew no world
  before this build. Now the layer draws it another way (its "mesh fallback", on by itself on such a card; the
  launcher says when your card is one). This has not been run on such a card yet: expect it to be slow, and
  please send the log and a screenshot whatever you see. To try the same path on a newer card, add
  `MESH_FALLBACK=1` under "Extra switches" (Advanced, "For testing") (the picture should not change; it gets slower).
- **6 GB cards** get a stricter memory profile ("minimal": fewer textures on the card, the largest ones a level
  softer). Ray tracing does not fit such a card: leave ray tracing off. Not yet run on a 6 GB card either:
  the log is what we need.
- Frame generation is off unless you turn it on (Advanced, "Smoothness"). It makes motion look smoother; it does
  not make the game run faster, and the frame rates we ask about are the real ones (the stats say them first).
  DLSS Frame Generation needs an RTX 40 card or newer and takes 1.5-2 GB of the card's memory: leave it off
  while testing ray tracing on a small card.
