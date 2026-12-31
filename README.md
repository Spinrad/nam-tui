# nam-tui: web pages

Served from this branch by GitHub Pages. nam-tui itself is on the
[main branch](https://github.com/Spinrad/nam-tui).

- `index.html`, `notebook/` and `_posts/`: the home page and the notebook, built by
  GitHub Pages with Jekyll. A note is a Markdown file in `_posts/`.
- `listen/`, at <https://spinrad.github.io/nam-tui/listen/>: Inside an amp model.
  One page with no dependency. No model runs in it: its sounds and figures were
  written in advance by `tools/build.py`.

To clone nam-tui without this branch and its 24 MB of sounds:

```sh
git clone --single-branch https://github.com/Spinrad/nam-tui
```

## Rebuild the sounds and the figures

Needs Python 3 with numpy, and ffmpeg. Put these next to `tools/amps.json`:

- `deluxe-a2.nam`, `deluxe.nam` and `jcm.nam`, from `library/models/` in
  [nam-wasm](https://github.com/tone-3000/nam-wasm);
- `recto.nam`, which is `Models/Amp/Mesa Dual Rectifier - Ch 3 Walt Heavy.nam` in
  the [Puke Amp Asset Library](https://github.com/ElectricGuitarInnovationLab/Puke-Amp).

`guitar_di.wav` is in `tests/fixtures/audio/` on the main branch.

```sh
python3 tools/build.py tools/amps.json guitar_di.wav listen
```

It takes about five minutes. Two things in `listen/` do not come from the script:
`cabinet.wav`, the start of `library/irs/celestion.wav` in nam-wasm, in 16-bit, and
the two short tables that `index.html` draws from it, `CLICK` and `SPEAKER`.

## Licenses

The pages, the script and the guitar recording are under nam-tui's
[BSD 3-Clause license](LICENSE). The models and the cabinet have their own:
[third-party notices](THIRD_PARTY_NOTICES.md).
