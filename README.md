# larp-dilih

## Running a build

### What you need
- Windows 10 or 11, 64-bit.
- A DirectX 12 graphics card with ray tracing and mesh shaders: NVIDIA RTX 20 series or newer, AMD RX 6000 or
  newer, or Intel Arc.
- 16 GB of RAM at least (32 GB recommended), and an SSD.
- An up-to-date graphics driver. DLSS needs an NVIDIA RTX card; other cards use FSR.
- Your own copy of the supported title. Nothing from it is included here.

### Steps
1. Download the latest release zip from the [Releases](../../releases) page.
2. Unzip it into its own folder (not inside the title's folder, and not in Program Files).
3. Run `larp-launcher.exe`.
   - The first time, it asks for the title's executable: pick it in your title's folder.
   - Windows SmartScreen or an antivirus may warn because the launcher is unsigned. The source is public (GPL).
4. Pick your settings (the defaults are fine) and press **Play**.
   - On an NVIDIA card, the first Play asks once for administrator rights to set a larger shader heap in the
     driver profile. Say yes; it is not asked again.
5. Before the first start the launcher prepares the shaders, with a progress bar. This takes a few minutes the
   first time and is only redone after an update, a driver update or a settings change.
6. The first load is the slowest; later starts are faster.

### In use
- **F10:** settings menu. **F9:** performance panel.
- A controller is recommended; keyboard and mouse work too (bindings in `controls.ini` beside the launcher).
- Settings and saves are in `data\` beside the launcher; shader caches are in `cache\`.

### Updating
Unzip the new version into a new folder, then move `data\` and `cache\` from the old folder into it.

### Reporting a problem
Send the newest log (`%LOCALAPPDATA%\larp-launcher\logs`, or `logs\play.log`), `BUILD.txt`, your graphics card
and driver version, and what you saw.
