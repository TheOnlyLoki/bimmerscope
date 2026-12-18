# Records docs/demo.gif: bmwa --demo against the synthetic car.
# Regenerate from the repository root with: vhs docs/demo.tape
# Needs vhs, ttyd, ffmpeg and a Rust toolchain. No BMW data is involved.

Output "docs/demo.gif"

Set Shell bash
Set Theme "Catppuccin Mocha"
Set FontFamily "Liberation Mono"
Set FontSize 14
Set Width 1400
Set Height 1080
Set Padding 20
Set Framerate 12
Set TypingSpeed 70ms

# Hidden: build, then a neutral shell in an empty temp dir, so no personal
# paths, user or host names show up.
Hide
Type "cargo build --release -p bmwa -q && echo BUILD-$((1+1))"
Enter
Wait+Screen@600s /BUILD-2/
Type "T=$(mktemp -d) && ln -s $PWD/target/release/bmwa $T/bmwa && cd $T && PATH=$T:$PATH && PS1='$ ' && clear"
Enter
Sleep 500ms
Show

Type "bmwa --demo"
Sleep 300ms
Enter
Sleep 1200ms

# Fault memory: scan the car.
Type "2"
Sleep 700ms
Type "S"
Sleep 3s

# The engine has faults. Browse the modules and come back.
Sleep 1500ms
Down
Sleep 200ms
Down
Sleep 200ms
Down
Sleep 200ms
Down
Sleep 200ms
Down
Sleep 200ms
Down
Sleep 1500ms
Up 6
Sleep 700ms

# Clear the engine faults (asks first). A lasting fault comes back.
Type "C"
Sleep 1500ms
Type "y"
Sleep 2500ms

# Live data: dials and chart move.
Type "3"
Sleep 800ms
Enter
Sleep 8s

# Adapter: a made-up demo cable.
Type "4"
Sleep 2s

Type "q"
Sleep 800ms
