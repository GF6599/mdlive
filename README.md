# 🪞 mdlive

A Markdown preview for the terminal. Open a file, or a folder of them, and read it the way a docs site shows it: headings, tables, code in colour, maths, diagrams and pictures. Save the file in your editor and the page draws again, at the same place.

![mdlive demo](doc/demo.gif)

## Install

On macOS, with Homebrew:

```sh
brew install gf6599/tap/mdlive
```

Each [release](https://github.com/GF6599/mdlive/releases) also carries archives for macOS and Linux, on Intel and ARM. The Linux binaries are static, so they run on any distribution.

From a clone, with the current stable Rust toolchain (1.99 builds it):

```sh
cargo install --path . --locked
```

## Usage

```sh
mdlive README.md    # read one file
mdlive docs         # pick a file from the tree of a folder
mdlive              # the tree of the current folder
```

The bar at the bottom names the keys for what you are doing, and `g?` lists every key. These are the ones to learn first:

| Key | Action |
|---|---|
| `j` / `k`, `C-d` / `C-u` | Scroll a line, or half a page |
| `gg` / `G` | Go to the top or the end. A count first, such as `12G`, goes to that line of the file |
| `]]` / `[[` | Next or previous section |
| `t` | Open or close the contents. With it open, the letter beside a section goes there |
| `-` | Open the file tree: every Markdown file of the git repository, or of the file's folder outside one |
| `/`, `n` / `N` | Search, then the next or previous match |
| `]l`, `Enter` | Mark the next link, then follow it. `C-o` goes back |
| `]p`, `Enter` | Mark the next picture, then open it on the whole screen. There `+` / `-` zoom, `h` `j` `k` `l` pan, `0` fits it again, `Space` pauses or plays a GIF or a video and `q` closes it |
| `za` | Open or close a fold, a `<details>` block |
| `V`, `y` | Select whole lines, then copy their Markdown source |
| `E` | Edit the file at the line at the top of the screen, in `$VISUAL` or `$EDITOR` |
| `q` | Quit |

The mouse works too: the wheel scrolls, a click picks a contents entry, a tree row or a link, a click on a picture opens it on the whole screen, and a drag selects lines and copies them when you let go.

### What a page shows

- **Live reload.** mdlive watches the file and draws it again on each save, under the same heading.
- **Links.** A link to another page opens it in mdlive, and a `#heading` link jumps to that heading. A web or mail link opens in the browser. A link with any other scheme stays closed, because link text can hide where it goes.
- **Copy.** `y` puts the selected source on the clipboard: through `pbcopy` on macOS, and through an OSC 52 code elsewhere, which the terminal must allow.
- **Maths.** `$…$` and `$$…$$` show as Unicode text. A matrix or a `cases` block takes one row per line, with its columns aligned.
- **Diagrams.** A Mermaid block shows as a picture in a terminal that draws pictures, and as box text in one that does not.
- **Pictures.** A terminal with the Kitty, iTerm2 or Sixel picture protocol, such as Ghostty, kitty, WezTerm or iTerm2, draws them in full. Other terminals, such as Terminal.app, draw them in half blocks. A half block shows two pixels per cell, so a picture there is blurry and small text in it is hard to read. A larger font gives fewer cells, so the picture gets fewer pixels. A picture from the web is never fetched, so opening a page makes no network call.
- **GIFs and videos.** A video file, `.mp4`, `.webm`, `.mov` or `.mkv`, linked as a picture or named in a `<video>` tag, shows its first frame on the page. An animated GIF or a video plays when you open it on the whole screen, in a loop. A video plays at 25 frames a second and with no sound. Video needs `ffmpeg` on your `PATH`, and the Homebrew cask does not install it, so run `brew install ffmpeg` for it. Without `ffmpeg`, the page shows the name of the video and says so.

### Where pictures come from

A relative path, such as `img/plot.png` or `../shared/plot.png`, starts at the folder of the Markdown file.

A path from the root, such as `/diagrams/plot.svg`, is found the way a docs site serves it. mdlive first tries the path as it stands on disk. Then it looks in `public/`, in `static/` and in the folder itself, starting at the folder of the page and going up one folder at a time. It stops at the root of the git repository, so it never takes a picture from another project.

### Read it on another device

```sh
mdlive --serve README.md              # on port 4747
mdlive --serve --port 8080 README.md  # on another port
```

`--serve` shows the file as a web page instead of in the terminal. It prints an address such as `http://192.168.1.20:4747/`, which a phone or another computer on the same network can open. The page shows its pictures and videos, found the way the terminal view finds them, and a link to another Markdown file opens that file as a page. The page takes the colours of the theme from the settings below. Code shows in colour, maths as text, and a Mermaid diagram as a picture, as in the terminal view. A click on a picture or a diagram shows it on the whole window, and `Esc` closes it. Each save shows on every open page within a moment, at the place the reader has scrolled to. Stop the server with `Ctrl-C`.

The server listens on every network interface and asks for no password. So every device on the network can read the file while it runs, which on a shared or public Wi-Fi includes strangers. It answers only for the file and for the pages, pictures and videos that its pages reference, inside the repository that holds the file, or the file's own folder outside one, and never for a file in a hidden folder such as `.git/`. Every other address gets `404`, so a `.env`, a key, the source code or a photo that no page shows stays on the machine. A bookmark of a linked page works once the first page has loaded since the server started. The page loads no picture from another site. It answers only a browser that reached it by an IP address, `localhost` or a `.local` name, so a web page on the internet cannot point its own domain at your machine and read the file. The page runs only that script from the server, so a `<script>` tag in the Markdown does nothing in the browser.

### Settings

mdlive reads `~/.config/mdlive/config.toml`, or `$XDG_CONFIG_HOME/mdlive/config.toml` when that variable is set. The file is optional, and it takes one key:

```toml
theme = "rose-pine"
```

The themes are `rose-pine`, which is the default, `catppuccin-mocha`, `tokyo-night`, `gruvbox-dark` and `nord`. The page shows the terminal's own background, so a terminal with opacity or a background picture shows through. A file with an unknown theme, an unknown key or a typo stops mdlive at startup with a message that names the problem.

## Development

The gate needs Node.js for the browser reload test, and CI runs it on Node.js 24. The test uses the built-in Node.js test runner, so it needs no package install.

```sh
just          # list every recipe
just tools    # install cargo-deny once, at the version the gate uses
just check    # the quality gate: clippy, the tests, cargo deny, then a format check
just demo     # record doc/demo.gif with vhs
```

## License

MIT.
