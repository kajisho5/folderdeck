<div align="center">

<img src="assets/icon-256.png" width="112" alt="">

# folderdeck

**フォルダの中身を、全部パワポに。**

画像・動画・PDF が入ったフォルダをドラッグするだけで、全部スライドにした .pptx を作る Windows アプリ

[ダウンロード（最新のバージョン）](https://github.com/kajisho5/folderdeck/releases/latest) ・ インストール不要 ・ ネット接続不要

<img src="docs/screenshot.png" width="600" alt="folderdeck の画面">

</div>

## できること

- **画像**：JPG / PNG / GIF / BMP / WebP / TIFF / HEIC（HEIC は劣化しない PNG にして貼る）
- **動画**：MP4 / MOV / M4V をパワポの中で再生できる形で入れる（表紙のコマ付き）
- **PDF**：1ページを1枚に
- 1枚目は**フォルダ名の表紙**、サブフォルダの前に**区切りスライド**（あとからパワポで直せる普通の文字）
- 写真の**縦横比は変えず**、上下左右の真ん中に置く。iPhone の縦写真も正しい向きで
- 設定：16:9 / 4:3、全体が収まる / 余白なしで埋める、名前順（1, 2, 10）/ 更新日時順、**元の画質 / 軽くする**（画像は全部 JPG・長辺1920px）、背景の白 / 黒
- Word・Excel など対象外のファイルは飛ばして、作ったあとに一覧で出す
- 同じ名前のパワポがあっても上書きしない（「(2)」を付ける）
- **自動アップデート**：起動時と6時間ごとに新しいバージョンを確認し、あれば自動で入れ替え（照合してから使い、失敗したら元に戻す）

## 使い方

1. [リリース](https://github.com/kajisho5/folderdeck/releases/latest)から zip をダウンロードして展開
2. `folderdeck.exe` を開いて、フォルダを窓にドラッグ（exe のアイコンにフォルダを重ねても可）
3. 「パワポを作る」を押す → 選んだフォルダと同じ場所に `フォルダ名.pptx` ができる

## しくみ

PowerPoint は使わず、.pptx を自前で組み立てています。必要な部品はすべて同梱です。

| 部品 | 役目 | 同梱のしかた |
|---|---|---|
| [egui / eframe](https://github.com/emilk/egui) | 画面 | exe に組み込み |
| [libheif](https://github.com/strukturag/libheif) + libde265 | HEIC の読み込み | exe に組み込み（LGPL-3.0） |
| [pdfium](https://github.com/bblanchon/pdfium-binaries) | PDF のページを画像に | `pdfium.dll` |
| [FFmpeg](https://ffmpeg.org/)（LGPL ビルド） | 動画の表紙のコマ | `ffmpeg.exe` |
| Noto Sans CJK JP | 画面の日本語 | 必要な文字だけ exe に組み込み（OFL） |

## 作り方（開発する人向け）

```sh
# Linux で試す場合（libheif-dev が必要）
cargo test --lib
FOLDERDECK_PDFIUM_DIR=<libpdfium のフォルダ> FOLDERDECK_FFMPEG=$(which ffmpeg) \
  cargo run --example make -- tests/sample
```

Windows 用の zip は GitHub Actions（`.github/workflows/release.yml`）で作ります。
`main` に入った時点で `Cargo.toml` のバージョンがまだ公開されていなければ、自動でリリースします。

## ライセンス

MIT（© 2026 SEVENTHWELL）。同梱している部品のライセンスは、配布 zip の `LICENSES` フォルダにあります。
