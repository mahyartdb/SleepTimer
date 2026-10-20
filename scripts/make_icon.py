"""Generate assets/icon.ico — soft blue crescent on transparent background."""

from __future__ import annotations

from pathlib import Path

try:
    from PIL import Image, ImageDraw
except ImportError as exc:
    raise SystemExit("Pillow is required. Run: pip install Pillow") from exc


def make_icon(path: Path) -> None:
    sizes = [16, 24, 32, 48, 64, 128, 256]
    images: list[Image.Image] = []
    for size in sizes:
        img = Image.new("RGBA", (size, size), (0, 0, 0, 0))
        draw = ImageDraw.Draw(img)
        margin = max(1, size // 10)
        # Outer disk
        draw.ellipse(
            [margin, margin, size - margin - 1, size - margin - 1],
            fill=(110, 168, 200, 255),
        )
        # Cut crescent
        offset = size // 5
        draw.ellipse(
            [margin + offset, margin - offset // 2, size - margin + offset // 2, size - margin - offset],
            fill=(0, 0, 0, 0),
        )
        images.append(img)
    path.parent.mkdir(parents=True, exist_ok=True)
    images[0].save(
        path,
        format="ICO",
        sizes=[(s, s) for s in sizes],
        append_images=images[1:],
    )
    print(f"Wrote {path}")


if __name__ == "__main__":
    root = Path(__file__).resolve().parent.parent
    make_icon(root / "assets" / "icon.ico")
