# Themes

[← Back to the README](../README.md)

> [!TIP]
> **The default theme was made for the macOS Terminal.app (with zsh and its
> default profile).** It is built from the terminal's standard colors, so
> in other terminals or color schemes some contrasts can be weak. For a
> clear, high-contrast look everywhere, use the **Dracula theme** from
> [`example.config.toml`](../example.config.toml).

## Dracula theme

To use it, copy the file to your configuration path (macOS shown here; on
Linux use `~/.config/kiekin/`, see [Configuration](configuration.md)):

```sh
mkdir -p ~/Library/Application\ Support/kiekin
curl -L https://raw.githubusercontent.com/javaLux/kiekin/main/example.config.toml \
  -o ~/Library/Application\ Support/kiekin/config.toml
```

The panes use the terminal's own background, so it looks best with a
[Dracula profile](https://draculatheme.com) in your terminal as well.

## Single elements

You can also change single elements. Every entry under `[theme]` is
optional and takes a foreground, a background and modifiers:

```toml
[theme]
key   = { fg = "#ff79c6", bg = "#44475a", modifiers = ["bold"] }
title = { fg = "light_cyan" }
```

## Color formats

Colors are names (`red`, `light_blue`, `dark_gray`, …), `"#rrggbb"` or an
index from 0 to 255; `"none"` lets the color underneath show through.
`kiekin --print-default-config` lists every element with its default.
