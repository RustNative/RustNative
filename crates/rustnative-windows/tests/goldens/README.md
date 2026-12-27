# Visual goldens

Each `.bmp` is a window as Windows painted it, kept once per *machine class*:
the edition (`client` or `server`, whose default fonts and theme differ) and
the system's DPI, as in `windows/client-96/`. `native::capture` takes and
compares them.

## The metric

Two numbers, both fixed in `assert_matches_golden`:

- **How far one pixel is off** (its ΔE): the largest difference of its red,
  green, and blue, 0 to 255. Up to **12** is the same pixel: text smoothing
  and rounding differ by less. This is a distance in sRGB, not a perceptual
  one (CIEDE2000): what is compared is flat fills, borders, and text, where
  a colour that is wrong is wrong by far more.
- **How many pixels are off**: more than **1 %** of the window fails.

A window of another size fails whatever its pixels are.

## A different machine is not a different rendering

A machine of another class differs in glyph shapes and metrics, which moves
several percent of the pixels (6.49 % was once seen) with nothing wrong. So the
limits are never widened for it: it gets its own directory. A class with no
golden fails, and writes its capture as `<name>.actual.bmp` to be looked at.

On the class a golden was made on, a difference over the limits is a change of
rendering. Look at the `.actual.bmp` beside it; if the change is wanted, record
it with `RUSTNATIVE_BLESS=1` and commit the image.
