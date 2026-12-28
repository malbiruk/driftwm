# Huge wallpapers

<!-- description: Use an image with billions of pixels as the background of the canvas. -->

https://github.com/user-attachments/assets/fb1cd5a1-242c-45d7-b302-952a15aaa24d

The background can be much larger than the screen: a map of the world or a photo with billions
of pixels, to pan over and to zoom out of.

The video shows the whole Earth with 137 billion pixels, a file of 112 GB. The scripts of
[gigapixel-earth](https://github.com/malbiruk/gigapixel-earth) make it. They need 150 GB of free
space and several hours. The images are [Sentinel-2 cloudless](https://s2maps.eu) by EOX IT Services
GmbH (contains modified Copernicus Sentinel data 2024), not for commercial use.

Such an image has to be a **tiled pyramidal TIFF**: cut into small squares, and stored in several
sizes. driftwm then loads only the squares in view, in the size that the zoom needs. A PNG or JPG
goes to the GPU as a whole, which takes about 8000 to 16000 pixels on a side at most.

## Converting an image

With [libvips](https://www.libvips.org/):

```bash
vips tiffsave input.jpg output.tif --tile --pyramid --bigtiff --compression=deflate
```

```toml
[background]
type = "tile"
path = "~/Pictures/output.tif"
```

`--compression=deflate` loses nothing, which is best for zooming in close. For a smaller file use
`--compression=jpeg --rgbjpeg`. Without `--rgbjpeg` driftwm can't read it.

With GDAL, for example for a GeoTIFF:

```bash
gdal_translate -of GTiff -co TILED=YES -co COMPRESS=DEFLATE input.tif output.tif
gdaladdo -r average output.tif 2 4 8 16 32
```

A Cloud-Optimized GeoTIFF is already such a file. If it has what the list below says, it works as
it is.

## What the file needs

If one of these is missing, the dot grid shows instead, and the message at the bottom of the
screen says why:

- A name with `.tif` or `.tiff`, and `type = "tile"`. The type `wallpaper` takes only PNG and JPG.
- 8-bit RGB or RGBA. Convert 16-bit, gray, CMYK and YCbCr images first.
- No compression, or PackBits, Deflate, LZW or JPEG. ZSTD, WebP and LERC can't be read.
- Square tiles in one plane, as both commands above write them.
- Smaller sizes, each half of the one before, down to one of at most 16384 pixels on the longer
  side.

`mirror_tile` does nothing here. Mirror the image itself for that look.

## On the canvas

- **Place:** the middle of the image is the middle of the canvas, so `Mod+A` goes there unless
  [`home`](bookmarks.md#home) is moved. The image repeats in every direction.
- **Sharpness:** at first the image is blurry, and it gets sharp as the squares load.
- **Memory:** `cache_budget_mb` in [`[background]`](background.md#cache_budget_mb) is how much each
  monitor keeps, 128 MB by default. If places that were sharp before are blurry again for a moment,
  raise it, above all on a screen with many pixels. Lower it on a computer with little memory. A
  small copy of the whole image comes on top.

## Where to find images

It has to be one file to download, a JPG, PNG or TIFF with more than about 16000 pixels on a side. A
web page that only shows a map in pieces isn't enough. The edges don't have to match, because the
next copy is far away.

- **Maps:** NASA's
  [Blue Marble](https://science.nasa.gov/earth/earth-observatory/the-blue-marble-true-color-global-imagery-at-1km-resolution/)
  is the whole Earth with up to 43200 × 21600 pixels, in the public domain.
- **Wikimedia Commons:** [large images](https://commons.wikimedia.org/wiki/Category:Large_images)
  and [gigapixel images](https://commons.wikimedia.org/wiki/Category:Gigapixel_images) have maps,
  panoramas and scans with 16000 to 40000 pixels. Each page names the license. If only a small copy
  downloads, see
  [downloading very large files](https://commons.wikimedia.org/wiki/Commons:Very_high-resolution_file_downloads).
- **Space:** the [Andromeda galaxy](https://esahubble.org/images/heic2501a/) of ESA/Hubble has
  42208 × 9870 pixels, with the license CC BY 4.0 (credit "ESA/Hubble"). NASA's pictures are in the
  public domain.
