# Charmbracelet VHS demo for tmux-deck
# Render from repo root: vhs tools/tmux-deck/demo/tmux-deck.tape

Output tools/tmux-deck/demo/tmux-deck.gif

Set Shell "bash"
Set FontSize 15
Set Width 1100
Set Height 640
Set Padding 18
Set Theme "Catppuccin Mocha"
Set TypingSpeed 35ms

Hide
Type "export PATH=$PWD/tools/tmux-deck/target/release:$PATH"
Enter
Type "export TMUX_DECK_SOCKET=tmux-deck-vhs-demo"
Enter
Type "unset TMUX"
Enter
Type "tmux -L $TMUX_DECK_SOCKET kill-server 2>/dev/null || true"
Enter
Type "tmux -L $TMUX_DECK_SOCKET -f /dev/null new-session -d -s agent-alpha 'sleep 120'"
Enter
Type "tmux -L $TMUX_DECK_SOCKET new-session -d -s agent-beta 'sleep 120'"
Enter
Type "tmux -L $TMUX_DECK_SOCKET new-session -d -s fleet-6b399999-cafe '/bin/zsh -f'"
Enter
Type "tmux -L $TMUX_DECK_SOCKET set-option -q -t fleet-6b399999-cafe @fleet_managed 1"
Enter
Type "tmux -L $TMUX_DECK_SOCKET set-option -q -t fleet-6b399999-cafe @shell_idle 1"
Enter
Type "clear"
Enter
Show

Type "# 1. Inspect isolated tmux workspace (zero-dep Rust, ~12ms)"
Enter
Sleep 400ms
Type "tmux-deck doctor"
Enter
Sleep 1500ms

Type "# 2. Reuse an idle unlabeled shell instead of spawning ghost tabs"
Enter
Sleep 400ms
Type "tmux-deck adopt-or-create --print-only"
Enter
Sleep 1500ms

Type "# 3. Assemble a live 2-tile monitor grid over active sessions"
Enter
Sleep 400ms
Type "tmux-deck grid --sessions agent-alpha,agent-beta --label watch-grid --print-only"
Enter
Sleep 1500ms

Type "# 4. Verify live mirror panes & grid metadata"
Enter
Sleep 400ms
Type "tmux -L $TMUX_DECK_SOCKET list-sessions -F '#{session_id}  #{session_name}  label=#{@fleet_label}  grid=#{@fleet_grid}'"
Enter
Sleep 2500ms

Hide
Type "tmux -L $TMUX_DECK_SOCKET kill-server 2>/dev/null || true"
Enter
Show
