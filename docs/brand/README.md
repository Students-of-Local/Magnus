# Detective Magnus

The name honors Albertus Magnus. The tilted head, black mask and soft brown eyes belong to a very good mastiff. His left paw grips the lens. Look for the same four-point glint on the brass rim, the cravat pin and the A in his name.

<img src="magnus-full.svg" alt="Magnus sitting with his right paw planted and his left paw holding a magnifying glass" width="384">

Use the [portrait](magnus.svg) at 48 px or larger, the [seated figure](magnus-full.svg) at 160 px or larger and the [wordmark](wordmark.svg) at 144 px or larger. The lettering uses custom outlines. Use deep green (#103d40) on light paper or cream (#fff1ce) on dark backgrounds. The SVG uses teal when a renderer ignores theme preferences.

## Edit the artwork

Start with the [seated master](magnus-full.svg) in this directory. Run `python3 -m unittest tools.brand` from the repository root to check the committed files. The test copies the assets from Git into an empty directory, removes the portrait there and rebuilds it from the master.

The illustration began with a generated reference based on photographs of Magnus. Its shapes were traced into color layers. The eyes, muzzle, brass lens and details were redrawn as paths. The SVGs contain no photos or external assets.

Edit the layers in magnus-full.svg and the lettering in wordmark.svg. To rebuild the portrait and check the export, run these commands from the repository root with Python 3.9 or newer.

```sh
python3 tools/brand.py
python3 tools/brand.py --check
```

## Prepare a shot

Use the full figure as the master. Preserve each group's local transforms. The portrait applies a curved crop over the same drawing.

- Rotate **investigate** around the elbow near (727, 849). It carries **left-foreleg**, **handle**, **grip**, **glass** and **glint** together. Keep the toes in front of the handle. The **shoulder** layer fills the area behind the arm.
- For a head tilt, parent **head**, **cap** and **pipe** together and turn them around (515, 535). Keep **eyes** and **muzzle** under **head**. Animate the reflection in **glass** separately.
- Keep **planted-paw** on the ground. The **tail**, **coat**, **pin** and **cravat** have separate layers. The **rim** filter follows the silhouette. In an editor without filter support, apply the outline to the posed group.

These are layers for posing a seated character. A walk cycle needs additional drawings.
