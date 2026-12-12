"""CI 用：tests/sample から作ったパワポの中身を確かめる。"""
import sys
import zipfile
from pptx import Presentation

path = sys.argv[1]
p = Presentation(path)
kinds = []
for s in p.slides:
    names = [str(sh.shape_type) for sh in s.shapes]
    kinds.append((s.slide_layout.name, names))
for i, k in enumerate(kinds, 1):
    print(i, k)
assert len(p.slides) == 10, f"スライドが {len(p.slides)} 枚（10 枚のはず）"
assert kinds[0][0] == "タイトル スライド"
assert [k[0] for k in kinds].count("セクション見出し") == 2
assert sum("MEDIA" in " ".join(k[1]) for k in kinds) == 1, "動画が1枚入っていない"
media = [n for n in zipfile.ZipFile(path).namelist() if n.startswith("ppt/media/")]
print(media)
assert any(n.endswith(".mp4") for n in media)
# 動画の表紙は JPG（長辺1920px以下）
assert sum(n.endswith(".jpeg") for n in media) >= 3, "1.jpg・10.jpg・動画の表紙で JPG が3つ以上あるはず"
# HEIC は PNG になっているはず（元の画質）
assert sum(n.endswith(".png") for n in media) >= 4, "HEIC・透明PNG・PDF2ページで PNG が4つ以上あるはず"
print("OK")
