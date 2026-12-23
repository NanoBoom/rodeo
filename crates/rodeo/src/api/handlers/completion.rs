use std::fmt::Write as _;

use crate::api::{CliContext, CliOutcome};

const HELP: &str = "usage:
  rodeo completion <bash|elvish|fish|powershell|zsh>";

const ROOT_COMMANDS: &[(&str, &str)] = &[
    ("config", "Manage configuration"),
    ("workspace", "Manage workspaces"),
    ("worktree", "Manage git worktrees"),
    ("tab", "Manage tabs"),
    ("pane", "Manage panes, layout, I/O, and hooks"),
    ("agent", "Manage agents"),
    ("terminal", "Attach to terminals and set window title"),
    ("notification", "Show a notification"),
    ("status", "Show client and hc server status"),
    ("api", "Inspect session state"),
    ("completion", "Generate shell completion script"),
    ("completions", "Generate shell completion script"),
    ("server", "Control hc server and reload live clients"),
    ("machine", "Manage connected hc machines"),
];

const SUBCOMMANDS: &[(&str, &[&str])] = &[
    ("config", &["check", "reset-keys"]),
    (
        "workspace",
        &[
            "list",
            "create",
            "get",
            "focus",
            "rename",
            "report-metadata",
            "close",
        ],
    ),
    ("worktree", &["list", "create", "open", "remove"]),
    (
        "tab",
        &["list", "create", "get", "focus", "rename", "close"],
    ),
    (
        "pane",
        &[
            "list",
            "current",
            "get",
            "layout",
            "process-info",
            "neighbor",
            "edges",
            "focus",
            "resize",
            "zoom",
            "rename",
            "input",
            "split",
            "swap",
            "move",
            "close",
            "read",
            "send-text",
            "send-keys",
            "run",
            "wait-output",
            "report-agent",
            "report-agent-session",
            "release-agent",
            "report-metadata",
        ],
    ),
    (
        "agent",
        &[
            "list",
            "get",
            "read",
            "send-keys",
            "prompt",
            "rename",
            "focus",
            "wait",
            "attach",
            "start",
            "explain",
        ],
    ),
    ("terminal", &["attach", "title"]),
    ("notification", &["show"]),
    ("status", &["server", "client"]),
    ("api", &["snapshot"]),
    (
        "completion",
        &["bash", "elvish", "fish", "powershell", "zsh"],
    ),
    (
        "completions",
        &["bash", "elvish", "fish", "powershell", "zsh"],
    ),
    ("server", &["stop", "reload-config"]),
    (
        "machine",
        &[
            "list",
            "status",
            "reconnect",
            "add",
            "rename",
            "remove",
            "rm",
            "enable",
            "disable",
        ],
    ),
];

pub fn handle(ctx: &CliContext, args: &[String]) -> CliOutcome {
    let Some(shell) = args.first().map(String::as_str) else {
        return CliOutcome::UsageError(HELP.to_owned());
    };
    if matches!(shell, "-h" | "--help" | "help") {
        return CliOutcome::Help(HELP.to_owned());
    }
    if ctx.machine.is_some() {
        return CliOutcome::UsageError("completion commands cannot be used with --machine".into());
    }
    if args.len() != 1 {
        return CliOutcome::UsageError(HELP.to_owned());
    }
    match generate(shell) {
        Some(script) => CliOutcome::RawText(script),
        None => CliOutcome::UsageError(format!("unknown shell: {shell}\n\n{HELP}")),
    }
}

pub fn generate(shell: &str) -> Option<String> {
    Some(match shell {
        "zsh" => gen_zsh(),
        "bash" => gen_bash(),
        "fish" => gen_fish(),
        "powershell" => gen_powershell(),
        "elvish" => gen_elvish(),
        _ => return None,
    })
}

fn gen_zsh() -> String {
    let mut cmds = String::new();
    for (name, desc) in ROOT_COMMANDS {
        let _ = writeln!(cmds, "        '{name}:{desc}'");
    }
    let mut cases = String::new();
    for (group, subs) in SUBCOMMANDS {
        let joined = subs.join(" ");
        let _ = writeln!(
            cases,
            "        {group})\n            local -a subs=({joined})\n            _describe 'subcommand' subs\n            ;;"
        );
    }
    format!(
        r#"#compdef rodeo

_rodeo() {{
    local -a global_opts=(
        '--session[Select hc session]:SESSION:'
        '--machine[Target connected hc machine]:MACHINE:'
        '--default-config[Print the default config]'
        '--help[Print help]'
        '-h[Print help]'
        '--version[Print version]'
        '-V[Print version]'
    )
    local -a commands=(
{cmds}    )
    local i=2
    local cmd=""
    local cmd_pos=0
    while (( i < CURRENT )); do
        local w="${{words[i]}}"
        if [[ "$w" == "--session" || "$w" == "--machine" ]]; then
            (( i += 2 ))
            continue
        fi
        if [[ "$w" == --session=* || "$w" == --machine=* ]]; then
            (( i += 1 ))
            continue
        fi
        if [[ "$w" == -* ]]; then
            (( i += 1 ))
            continue
        fi
        cmd="$w"
        cmd_pos=$i
        break
    done
    if (( CURRENT == cmd_pos || cmd_pos == 0 )); then
        if [[ "${{words[CURRENT-1]}}" == "--session" || "${{words[CURRENT-1]}}" == "--machine" ]]; then
            return
        fi
        _arguments -s "${{global_opts[@]}}"
        _describe 'command' commands
        return
    fi
    if (( CURRENT == cmd_pos + 1 )); then
        case "$cmd" in
{cases}        esac
        return
    fi
    if [[ "$cmd" == "terminal" && "${{words[cmd_pos+1]}}" == "title" ]] && (( CURRENT == cmd_pos + 2 )); then
        local -a title_subs=(set clear)
        _describe 'title subcommand' title_subs
    fi
}}

if [ "$funcstack[1]" = "_rodeo" ]; then
    _rodeo "$@"
else
    compdef _rodeo rodeo
fi
"#
    )
}

fn gen_bash() -> String {
    let root_names = ROOT_COMMANDS
        .iter()
        .map(|(n, _)| *n)
        .collect::<Vec<_>>()
        .join(" ");
    let mut cases = String::new();
    for (group, subs) in SUBCOMMANDS {
        let joined = subs.join(" ");
        let _ = writeln!(
            cases,
            "        {group})\n            COMPREPLY=( $(compgen -W \"{joined}\" -- \"$cur\") )\n            return 0\n            ;;"
        );
    }
    format!(
        r#"_rodeo() {{
    local cur prev opts i cmd cmd_pos
    COMPREPLY=()
    cur="${{COMP_WORDS[COMP_CWORD]}}"
    prev="${{COMP_WORDS[COMP_CWORD-1]}}"
    opts="--session --machine --default-config --help -h --version -V"
    if [[ "$prev" == "--session" || "$prev" == "--machine" ]]; then
        return 0
    fi
    cmd=""
    cmd_pos=0
    i=1
    while [[ $i -lt $COMP_CWORD ]]; do
        case "${{COMP_WORDS[i]}}" in
            --session|--machine)
                i=$((i + 2))
                continue
                ;;
            --session=*|--machine=*|-*)
                i=$((i + 1))
                continue
                ;;
            *)
                cmd="${{COMP_WORDS[i]}}"
                cmd_pos=$i
                break
                ;;
        esac
    done
    if [[ -z "$cmd" ]]; then
        COMPREPLY=( $(compgen -W "{root_names} $opts" -- "$cur") )
        return 0
    fi
    if [[ $COMP_CWORD -eq $((cmd_pos + 1)) ]]; then
        case "$cmd" in
{cases}        esac
        return 0
    fi
    if [[ "$cmd" == "terminal" && "${{COMP_WORDS[cmd_pos+1]}}" == "title" && $COMP_CWORD -eq $((cmd_pos + 2)) ]]; then
        COMPREPLY=( $(compgen -W "set clear" -- "$cur") )
        return 0
    fi
    return 0
}}
complete -F _rodeo rodeo
"#
    )
}

fn gen_fish() -> String {
    let mut out = String::from(
        "function __rodeo_tokens\n\
         \tset -l tokens (commandline -opc)\n\
         \tset -e tokens[1]\n\
         \tset -l skip 0\n\
         \tset -l out\n\
         \tfor tok in $tokens\n\
         \t\tif test $skip -eq 1\n\
         \t\t\tset skip 0\n\
         \t\t\tcontinue\n\
         \t\tend\n\
         \t\tswitch $tok\n\
         \t\t\tcase --session --machine\n\
         \t\t\t\tset skip 1\n\
         \t\t\tcase '-*'\n\
         \t\t\t\tcontinue\n\
         \t\t\tcase '*'\n\
         \t\t\t\tset -a out $tok\n\
         \t\tend\n\
         \tend\n\
         \tif test $skip -eq 1\n\
         \t\techo __EXPECT_VAL__\n\
         \t\treturn\n\
         \tend\n\
         \tstring join ' ' -- $out\n\
         end\n\
         complete -c rodeo -f\n\
         complete -c rodeo -l session -x -d 'Select hc session'\n\
         complete -c rodeo -l machine -x -d 'Target connected hc machine'\n\
         complete -c rodeo -l default-config -d 'Print the default config'\n\
         complete -c rodeo -s h -l help -d 'Print help'\n\
         complete -c rodeo -s V -l version -d 'Print version'\n",
    );
    for (name, desc) in ROOT_COMMANDS {
        let _ = writeln!(
            out,
            "complete -c rodeo -n 'test -z \"$(__rodeo_tokens)\"' -a '{name}' -d '{desc}'"
        );
    }
    for (group, subs) in SUBCOMMANDS {
        for sub in *subs {
            let _ = writeln!(
                out,
                "complete -c rodeo -n 'test \"$(__rodeo_tokens)\" = \"{group}\"' -a '{sub}'"
            );
        }
    }
    for sub in ["set", "clear"] {
        let _ = writeln!(
            out,
            "complete -c rodeo -n 'test \"$(__rodeo_tokens)\" = \"terminal title\"' -a '{sub}'"
        );
    }
    out
}

fn gen_powershell() -> String {
    let root_names = ROOT_COMMANDS
        .iter()
        .map(|(n, _)| format!("'{n}'"))
        .collect::<Vec<_>>()
        .join(", ");
    let mut cases = String::new();
    for (group, subs) in SUBCOMMANDS {
        let joined = subs
            .iter()
            .map(|s| format!("'{s}'"))
            .collect::<Vec<_>>()
            .join(", ");
        let _ = writeln!(cases, "        '{group}' {{ @({joined}) }}");
    }
    format!(
        r#"Register-ArgumentCompleter -Native -CommandName 'rodeo' -ScriptBlock {{
    param($wordToComplete, $commandAst, $cursorPosition)
    $elements = $commandAst.CommandElements
    $i = 1
    $cmd = $null
    $cmdPos = 0
    $expectVal = $false
    while ($i -lt $elements.Count) {{
        $tok = $elements[$i].Extent.Text
        if ($tok -eq '--session' -or $tok -eq '--machine') {{
            if (($i + 1) -ge $elements.Count) {{
                $expectVal = $true
                break
            }}
            $i += 2
            continue
        }}
        if ($tok -like '--session=*' -or $tok -like '--machine=*' -or $tok -like '-*') {{
            $i += 1
            continue
        }}
        $cmd = $tok
        $cmdPos = $i
        break
    }}
    $prevTok = if ($elements.Count -ge 2) {{ $elements[$elements.Count - 2].Extent.Text }} else {{ '' }}
    $candidates = if (($expectVal -and $wordToComplete -eq '') -or ($wordToComplete -ne '' -and ($prevTok -eq '--session' -or $prevTok -eq '--machine'))) {{
        @()
    }} elseif ($null -eq $cmd -or ($elements.Count -eq ($cmdPos + 1) -and $wordToComplete -ne '')) {{
        @({root_names}, '--session', '--machine', '--default-config', '--help', '--version')
    }} elseif ($cmd -eq 'terminal' -and $elements.Count -ge ($cmdPos + 2) -and $elements[$cmdPos + 1].Extent.Text -eq 'title' -and ($elements.Count -eq ($cmdPos + 2) -or ($elements.Count -eq ($cmdPos + 3) -and $wordToComplete -ne ''))) {{
        @('set', 'clear')
    }} elseif ($elements.Count -eq ($cmdPos + 1) -or ($elements.Count -eq ($cmdPos + 2) -and $wordToComplete -ne '')) {{
        switch ($cmd) {{
{cases}            default {{ @() }}
        }}
    }} else {{
        @()
    }}
    $candidates | Where-Object {{ $_ -like "$wordToComplete*" }} | ForEach-Object {{
        [System.Management.Automation.CompletionResult]::new($_, $_, 'ParameterValue', $_)
    }}
}}
"#
    )
}

fn gen_elvish() -> String {
    let mut root_lines = String::new();
    for (name, desc) in ROOT_COMMANDS {
        let _ = writeln!(root_lines, "        cand {name} '{desc}'");
    }
    let mut cases = String::new();
    for (group, subs) in SUBCOMMANDS {
        let mut lines = String::new();
        for sub in *subs {
            let _ = writeln!(lines, "            cand {sub} '{sub}'");
        }
        let _ = writeln!(cases, "        &'rodeo;{group}'= {{\n{lines}        }}");
    }
    let _ = writeln!(
        cases,
        "        &'rodeo;terminal;title'= {{\n            cand set 'set'\n            cand clear 'clear'\n        }}"
    );
    format!(
        r#"use builtin;
use str;

set edit:completion:arg-completer[rodeo] = {{|@words|
    fn spaces {{|n|
        if (> $n 0) {{
            builtin:repeat $n ' ' | str:join ''
        }} else {{
            put ''
        }}
    }}
    fn cand {{|text desc|
        edit:complex-candidate $text &display=$text' '(spaces (- 24 (wcswidth $text)))$desc
    }}
    var command = 'rodeo'
    var skip = $false
    for word $words[1..-1] {{
        if $skip {{
            set skip = $false
            continue
        }}
        if (or (==s $word '--session') (==s $word '--machine')) {{
            set skip = $true
            continue
        }}
        if (str:has-prefix $word '-') {{
            continue
        }}
        set command = $command';'$word
    }}
    if $skip {{
        return
    }}
    var completions = [
        &'rodeo'= {{
{root_lines}            cand --session 'Select hc session'
            cand --machine 'Target connected hc machine'
            cand --default-config 'Print the default config'
            cand --help 'Print help'
            cand --version 'Print version'
        }}
{cases}    ]
    if (has-key $completions $command) {{
        $completions[$command]
    }}
}}
"#
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_all_five_supported_shells() {
        for shell in ["bash", "elvish", "fish", "powershell", "zsh"] {
            let script = generate(shell).expect(shell);
            assert!(script.contains("rodeo"), "{shell}");
            assert!(script.contains("workspace"), "{shell}");
            assert!(script.contains("machine"), "{shell}");
            assert!(script.contains("notification"), "{shell}");
            assert!(script.contains("reload-config"), "{shell}");
            assert!(script.contains("title"), "{shell}");
            assert!(script.contains("set"), "{shell}");
            assert!(script.contains("clear"), "{shell}");
            assert!(script.contains("rm"), "{shell}");
        }
        let zsh = generate("zsh").unwrap();
        assert!(zsh.starts_with("#compdef rodeo"));
        assert!(!zsh.contains("--session=["));
        assert!(zsh.contains("compdef _rodeo rodeo"));
        assert!(zsh.contains("if [ \"$funcstack[1]\" = \"_rodeo\" ]; then"));
        assert!(zsh.contains("while (( i < CURRENT ))"));
        assert!(zsh.contains("\"${global_opts[@]}\""));

        let fish = generate("fish").unwrap();
        assert!(fish.contains("function __rodeo_tokens"));
        assert!(fish.contains("-l session -x"));
        assert!(fish.contains("-l machine -x"));
        assert!(fish.contains("test \"$(__rodeo_tokens)\" = \"status\""));
        assert!(!fish.contains("__fish_seen_subcommand_from status"));

        let elvish = generate("elvish").unwrap();
        assert!(elvish.contains("if (> $n 0)"));
        assert!(elvish.contains("(- 24 (wcswidth $text))"));
        assert!(elvish.contains("if $skip {"));

        let ps = generate("powershell").unwrap();
        assert!(ps.contains("$wordToComplete -ne ''"));
        assert!(ps.contains(".Extent.Text"));
        assert!(ps.contains("$expectVal"));
        assert!(!ps.contains(".Value"));
        assert!(ps.contains("terminal;title") || ps.contains("'title'"));

        assert!(generate("tcsh").is_none());
    }
}
