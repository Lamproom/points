# bash completion for points
_points() {
    local cur prev cmds
    cur="${COMP_WORDS[COMP_CWORD]}"
    prev="${COMP_WORDS[COMP_CWORD-1]}"
    cmds="toggle show hide open hw hardware vol mute pick next mute-workspace move listen rules muted unmute probe ls why status doctor bar daemon restart --version --help"
    if [ "$COMP_CWORD" -eq 1 ]; then
        COMPREPLY=($(compgen -W "$cmds" -- "$cur"))
        return
    fi
    case "${COMP_WORDS[1]}" in
        toggle|show) COMPREPLY=($(compgen -W "--center --view --tab mixer devices log" -- "$cur")) ;;
        open) COMPREPLY=($(compgen -W "--view --tab mixer patchbay hardware log" -- "$cur")) ;;
        hw|hardware) COMPREPLY=($(compgen -W "scarlett yeti arctis --json" -- "$cur")) ;;
        vol) COMPREPLY=($(compgen -W "up down +5 -5 --input --quiet" -- "$cur")) ;;
        mute) COMPREPLY=($(compgen -W "on off toggle --input --quiet" -- "$cur")) ;;
        pick|next) COMPREPLY=($(compgen -W "--input" -- "$cur")) ;;
        move) COMPREPLY=($(compgen -W "default" -- "$cur")) ;;
        listen) COMPREPLY=($(compgen -W "on off" -- "$cur")) ;;
        rules) COMPREPLY=($(compgen -W "test" -- "$cur")) ;;
        muted) COMPREPLY=($(compgen -W "--json" -- "$cur")) ;;
        ls|status|doctor) COMPREPLY=($(compgen -W "--json" -- "$cur")) ;;
        why) COMPREPLY=($(compgen -W "--json" -- "$cur")) ;;
    esac
}
complete -F _points points
