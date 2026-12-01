# A short 16:9 clip of `token-max doctor` for posting, on the same synthetic transcripts as
# walk.tape but sixty times as many sessions, so the scan's progress shows: the scan, the
# checklist with its savings, and the edit written.
# Regenerate from the repository root after `cargo build --release`:
#   nix shell nixpkgs#vhs nixpkgs#python3 -c vhs assets/demo/social.tape

Output .tmp/social.mp4
Output .tmp/social.gif

Set Shell bash
Set FontSize 22
Set Width 1280
Set Height 720
Set Padding 24
Set TypingSpeed 60ms
Set Theme "Catppuccin Mocha"

Hide
# As in walk.tape: a clean environment on a synthetic home, so nothing from this machine
# shows, and any setup failure ends the shell before the scripted answers run.
Type `{ rm -rf .tmp/demo && python3 assets/demo/home.py .tmp/demo 1500 && exec env -i HOME="$PWD/.tmp/demo" PATH="$PWD/target/release:$PATH" TERM=xterm-256color LANG=C.UTF-8 PS1='$ ' bash --norc --noprofile; } || exit 1`
Enter
# Writing 1500 sessions takes a few seconds.
Sleep 5s
Type "cd && clear"
Enter
Sleep 500ms
Show

Type "token-max doctor"
Sleep 400ms
Enter
Sleep 2s
# Usage credits, as in walk.tape.
Type "a"
Sleep 300ms
Enter
# The scan's progress, however long it takes here, then the checklist with the 1h cache
# already checked.
Wait+Screen@60s /Review diff/
Sleep 3s
Enter
Sleep 3s
Type "y"
Sleep 2s
# No to vibes, so the clip ends on the saving.
Type "n"
Sleep 3s
