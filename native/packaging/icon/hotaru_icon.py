"""Hotaru's icon: a firefly (蛍) flying at night, its body glowing warm, light trails curving
behind it. The master is hotaru-source.png (512x512); every size is made from it.
hotaru-mark.png is the same firefly without the tile, for the title on the start screen.
Run it after changing the master:

    cd native && python3 packaging/icon/hotaru_icon.py

It writes ui/icons/hotaru.png (the window), packaging/windows/hotaru.ico (exe, installer,
shortcuts), packaging/icon/favicon.txt (the website's <link rel="icon"> lines), and the
firefly alone: ui/icons/hotaru-mark.png and packaging/icon/logo.txt (the website's title logo).
"""
import base64, io, os
from PIL import Image, ImageFilter


def size(src, n):
    img = src.resize((n, n), Image.LANCZOS)
    # small sizes get a little sharpening so the wings and the glow stay crisp
    return img.filter(ImageFilter.UnsharpMask(1, 60, 2)) if n <= 48 else img


def png_data_uri(img):
    buf = io.BytesIO(); img.save(buf, 'PNG')
    return 'data:image/png;base64,' + base64.b64encode(buf.getvalue()).decode()


if __name__ == '__main__':
    root = os.path.normpath(os.path.join(os.path.dirname(__file__), '..', '..'))
    src = Image.open(os.path.join(root, 'packaging/icon/hotaru-source.png')).convert('RGBA')
    sizes = {n: size(src, n) for n in (16, 32, 48, 64, 128, 256)}
    sizes[256].save(os.path.join(root, 'ui/icons/hotaru.png'))
    sizes[256].save(os.path.join(root, 'packaging/windows/hotaru.ico'), format='ICO',
                    sizes=[(s, s) for s in sizes], append_images=[sizes[s] for s in sizes if s != 256])
    with open(os.path.join(root, 'packaging/icon/favicon.txt'), 'w') as f:
        f.write(f'<link rel="icon" sizes="16x16" href="{png_data_uri(sizes[16])}">\n')
        f.write(f'<link rel="icon" sizes="32x32" href="{png_data_uri(sizes[32])}">\n')
    mark = Image.open(os.path.join(root, 'packaging/icon/hotaru-mark.png')).convert('RGBA')
    mark = mark.resize((64, 64), Image.LANCZOS)
    mark.save(os.path.join(root, 'ui/icons/hotaru-mark.png'))
    with open(os.path.join(root, 'packaging/icon/logo.txt'), 'w') as f:
        f.write(png_data_uri(mark) + '\n')
    print('wrote ui/icons/hotaru.png, ui/icons/hotaru-mark.png, packaging/windows/hotaru.ico,'
          ' packaging/icon/favicon.txt, packaging/icon/logo.txt')
