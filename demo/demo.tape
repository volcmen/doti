# Regenerate with:  cargo build --release && vhs demo/demo.tape
# Requires https://github.com/charmbracelet/vhs. The session runs in a throwaway
# world (its own HOME, config and state directories); nothing of yours is touched.

Output assets/demo.gif

Set Shell "bash"
Set FontSize 16
Set Width 1400
Set Height 800
Set Padding 12
Set TypingSpeed 60ms

# --- build the throwaway world (hidden) -------------------------------------
Hide
Type `W=$(mktemp -d) && export HOME=$W/home XDG_CONFIG_HOME=$W/cfg XDG_STATE_HOME=$W/state && R=$W/dotfiles` Enter
Type `mkdir -p $HOME/.config/kitty $HOME/.config/fish $R/home/.config/kitty $R/.git` Enter
Type `printf 'font_size 11\nbackground #101010\nscrollback_lines 5000\n' > $R/home/.config/kitty/kitty.conf` Enter
Type `printf 'font_size 13\nbackground #101010\nscrollback_lines 10000\n' > $HOME/.config/kitty/kitty.conf` Enter
Type `printf 'export EDITOR=nvim\n' | tee $R/home/.bashrc > $HOME/.bashrc` Enter
Type `printf 'set -g fish_greeting\n' > $HOME/.config/fish/config.fish` Enter
Type `printf 'export PATH=$HOME/bin:$PATH\n' > $HOME/.profile` Enter
Type `export PATH=$PWD/target/release:$PATH DOTI_REPO=$R` Enter
Type `clear` Enter
Show

# --- the tour ---------------------------------------------------------------
Type "doti" Enter
Sleep 1.5s

# browse: the diff shows which side changed
Down 3
Sleep 1.2s

# apply asks first; the dialog starts on Cancel
Type "a"
Sleep 2s
Escape
Sleep 600ms

# filter, mark and look at help
Type "/kitty"
Sleep 900ms
Enter
Sleep 600ms
Escape
Type "?"
Sleep 2s
Escape

# apply for real, then undo it
Type "a"
Sleep 1s
Type "y"
Sleep 1.5s
Type "u"
Sleep 1.5s
Type "y"
Sleep 1.5s

# add a file from the Untracked tab
Type "2"
Sleep 900ms
Type "j"
Type "a"
Sleep 1.5s

Type "q"
Sleep 500ms
