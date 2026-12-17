# task2habitica-rs

Bidirectional sync tool between [Taskwarrior](https://taskwarrior.org) and [Habitica](https://habitica.com).

## Features

- ✅ Bidirectional sync between Taskwarrior and Habitica
- ✅ Automatic task creation, updates, and completion tracking
- ✅ Task difficulty mapping (trivial/easy/medium/hard)
- ✅ Support for todos and dailies

## Requirements

- Rust 1.89 or higher
- Taskwarrior 3.4.2 or higher
- Habitica account

## Installation

### Using Cargo (Recommended)

```bash
cargo install --locked task2habitica
task2habitica setup
```

The `setup` command will interactively:
- Install Taskwarrior hook scripts
- Configure required UDAs in your `.taskrc`
- Prompt for your Habitica credentials
- Validate your API connection
- Save credentials in a private credentials file without changing your shell profile

### From Source

```bash
# Clone the repository
git clone https://github.com/mainframev/task2habitica-rs.git

# Build the release binary
cargo build --release --locked

# Install the binary
cp target/release/task2habitica /usr/local/bin/

# Run interactive setup
task2habitica setup
```

## Configuration

The `task2habitica setup` command handles all configuration automatically. If you prefer manual configuration, see the sections below.

### Manual Configuration

#### Habitica Credentials

Credentials are read per value from environment variables, then the credentials file, then `.taskrc`.
Empty values fall back to the next source.

##### Credentials file (recommended)

Run `task2habitica setup` to create a private credentials file. No shell configuration is needed.
The default path is:

- Linux: `~/.config/task2habitica/credentials` (or `$XDG_CONFIG_HOME/task2habitica/credentials`)
- macOS: `~/Library/Application Support/task2habitica/credentials`
- Windows: `%APPDATA%\task2habitica\credentials`

Set `TASK2HABITICA_CREDENTIALS` to use a different file path.
For manual configuration, create the parent directory and add:

```text
# Habitica credentials
HABITICA_USER_ID=YOUR_USER_ID
HABITICA_API_KEY=YOUR_API_KEY
```

Whitespace and one pair of surrounding single or double quotes are trimmed. Unknown keys are ignored.
Values must not contain newlines. On Unix, restrict access to your account:

```bash
# Use your credentials file path; this example is for Linux.
chmod 600 ~/.config/task2habitica/credentials
```

Setup writes the file with mode `0600` on Unix. On Windows, use file permissions to restrict access to your account.
Keep this file out of public repositories.

##### Environment Variables

```bash
export HABITICA_USER_ID=YOUR_USER_ID
export HABITICA_API_KEY=YOUR_API_KEY
```

Environment variables take precedence over the credentials file.
If an older setup saved credentials in your shell profile, setup leaves them unchanged and prints a notice.
You may want to remove those exports manually, since profiles are often world-readable or published.
Unset the variables in your current shell too if you want to use the credentials file immediately.

##### .taskrc

Add your Habitica user ID and API key to your `taskrc` file:

```
habitica.user_id=YOUR_USER_ID
habitica.api_key=YOUR_API_KEY
```

You can find these in your Habitica account settings under _Site Data tab_.

#### Required UDAs

Add the following User Defined Attributes (UDAs) to your `.taskrc` (automatically added by `task2habitica setup`):

```
uda.habitica_uuid.label=Habitica UUID
uda.habitica_uuid.type=string

uda.habitica_difficulty.label=Habitica Difficulty
uda.habitica_difficulty.type=string
uda.habitica_difficulty.values=trivial,easy,medium,hard

uda.habitica_task_type.label=Habitica Task Type
uda.habitica_task_type.type=string
uda.habitica_task_type.values=daily,todo
```

#### Hook Scripts

Existing users: re-run `task2habitica setup` and accept the hook overwrite prompts to install faster hooks.

The setup command installs hook scripts to your Taskwarrior hooks directory. This
location differs between Taskwarrior versions, so resolve it from your own config
instead of assuming a fixed path:

```bash
# Taskwarrior looks for hooks in <data.location>/hooks (or rc.hooks.location if set).
# This works for both Taskwarrior 2.x (default ~/.task) and 3.x (often ~/.local/share/task):
HOOKS_DIR="$(task _get rc.hooks.location)"
[ -z "$HOOKS_DIR" ] && HOOKS_DIR="$(task _get rc.data.location)/hooks"

mkdir -p "$HOOKS_DIR"
cp hooks/* "$HOOKS_DIR"/
chmod +x "$HOOKS_DIR"/*.task2habitica
```

Verify Taskwarrior detects them as active:

```bash
task diagnostics | grep -A5 Hooks
```

#### Optional: Configure Task Notes

By default, task notes are stored in `~/.task/notes/`. You can customize this:

```
rc.tasknote.location=~/.task/notes/
rc.tasknote.prefix=[tasknote]
rc.tasknote.extension=.txt
```

## Usage

### Automatic Sync (via Hooks)

Once installed, the hooks will automatically sync your tasks:

- **on-add**: When you add a task in Taskwarrior, it's created on Habitica
- **on-modify**: When you modify a task, changes are synced to Habitica
- **on-exit**: Displays stat changes (HP, MP, Exp, Gold) when Taskwarrior exits

If Habitica cannot be reached or syncing fails, Taskwarrior still saves your change
and shows a `task2habitica: not synced` warning. New, unlinked pending tasks are
pushed by the next `task2habitica sync` once the problem is fixed. Completions made
while offline are not scored on Habitica yet; failed changes are not queued for
replay.

Example:

```bash
task add "Buy groceries"
task 1 done
# Stats will be displayed on exit
```

### Manual Sync

To manually sync all tasks:

```bash
task2habitica sync
```

Sync stops without changes if Habitica's task list is empty and an open linked task would be removed, or if at least five and more than half of open linked tasks would be removed.
This protects against deleting Taskwarrior tasks when Habitica's list looks wrong or the credentials point to another account.
Check `HABITICA_USER_ID` and your Habitica tasks before using `task2habitica sync --force` to override this guard.

This is useful when:

- You've added tasks on Habitica and want to import them
- Initial setup to sync existing tasks
- Recovering from sync issues

Use `--verbose` flag for detailed output:

```bash
task2habitica sync --verbose
```

### Task Difficulty

Set task difficulty using the `habitica_difficulty` UDA:

```bash
task add "Easy task" habitica_difficulty:easy
task add "Hard boss fight" habitica_difficulty:hard
```

Difficulty levels:

- `trivial`: 0.1 priority in Habitica
- `easy`: 1.0 priority (default)
- `medium`: 1.5 priority
- `hard`: 2.0 priority

### Task Types

Specify task type using the `habitica_task_type` UDA:

```bash
task add "Daily exercise" habitica_task_type:daily
task add "One-time task" habitica_task_type:todo
```

### Task Notes

Task notes from Habitica are stored as separate files in `~/.task/notes/`:

```bash
# Notes are automatically synced
task 1 annotate "This is an annotation, not a note"
# The Habitica notes field will be saved to ~/.task/notes/<uuid>.txt
```

## How It Works

### Bidirectional Sync

The sync process:

1. **Taskwarrior-only tasks**: Pushed to Habitica with a new Habitica UUID
2. **Habitica-only tasks**: Imported to Taskwarrior
3. **Tasks on both sides**:
   - If identical, no action taken
   - If different, most recently modified version wins
   - Modification timestamps are compared to resolve conflicts

### Status Mapping

| Taskwarrior Status | Habitica Status | Sync Behavior              |
| ------------------ | --------------- | -------------------------- |
| pending            | pending         | Synced                     |
| waiting            | pending         | Synced                     |
| completed          | completed       | Synced, scored on Habitica |
| deleted            | (deleted)       | Not synced                 |
| recurring          | (template)      | Not synced                 |

## Support

- Issues: https://github.com/mainframev/task2habitica-rs/issues
- Habitica: https://habitica.com
- Taskwarrior: https://taskwarrior.org
