# fish completion for points
set -l cmds toggle show hide open hw hardware vol mute pick next mute-workspace move listen rules muted unmute probe ls why status doctor bar daemon restart
complete -c points -f
complete -c points -n "not __fish_seen_subcommand_from $cmds" -a toggle -d 'open or close the drawer'
complete -c points -n "not __fish_seen_subcommand_from $cmds" -a show -d 'open the drawer'
complete -c points -n "not __fish_seen_subcommand_from $cmds" -a hide -d 'close the drawer'
complete -c points -n "not __fish_seen_subcommand_from $cmds" -a open -d 'open the Mixer & Patchbay window'
complete -c points -n "not __fish_seen_subcommand_from $cmds" -a hw -d 'hardware interface controls'
complete -c points -n "not __fish_seen_subcommand_from $cmds" -a hardware -d 'hardware interface controls'
complete -c points -n "not __fish_seen_subcommand_from $cmds" -a vol -d 'change the volume'
complete -c points -n "not __fish_seen_subcommand_from $cmds" -a mute -d 'mute the output or the mic'
complete -c points -n "not __fish_seen_subcommand_from $cmds" -a pick -d 'make a device the default'
complete -c points -n "not __fish_seen_subcommand_from $cmds" -a next -d 'the next device that is on'
complete -c points -n "not __fish_seen_subcommand_from $cmds" -a mute-workspace -d 'mute a workspace'
complete -c points -n "not __fish_seen_subcommand_from $cmds" -a move -d 'send one app to another device'
complete -c points -n "not __fish_seen_subcommand_from $cmds" -a listen -d 'hold to listen to held apps'
complete -c points -n "not __fish_seen_subcommand_from $cmds" -a rules -d 'routing rules and their replay'
complete -c points -n "not __fish_seen_subcommand_from $cmds" -a muted -d 'apps that will start muted'
complete -c points -n "not __fish_seen_subcommand_from $cmds" -a unmute -d 'let an app start unmuted again'
complete -c points -n "not __fish_seen_subcommand_from $cmds" -a probe -d 'find a device by ear'
complete -c points -n "not __fish_seen_subcommand_from $cmds" -a ls -d 'outputs, inputs and apps'
complete -c points -n "not __fish_seen_subcommand_from $cmds" -a why -d 'the route log'
complete -c points -n "not __fish_seen_subcommand_from $cmds" -a status -d 'the daemon and the lamp'
complete -c points -n "not __fish_seen_subcommand_from $cmds" -a doctor -d 'check the config, the daemon and its tools'
complete -c points -n "not __fish_seen_subcommand_from $cmds" -a bar -d 'the waybar module'
complete -c points -n "not __fish_seen_subcommand_from $cmds" -a daemon -d 'run the daemon'
complete -c points -n "not __fish_seen_subcommand_from $cmds" -a restart -d 'restart the daemon'
complete -c points -n "__fish_seen_subcommand_from toggle show" -l center -d 'open at the middle of the bar'
complete -c points -n "__fish_seen_subcommand_from toggle show" -l view -xa 'mixer devices log'
complete -c points -n "__fish_seen_subcommand_from toggle show" -l tab -xa 'mixer devices log'
complete -c points -n "__fish_seen_subcommand_from open" -l view -xa 'mixer patchbay hardware log'
complete -c points -n "__fish_seen_subcommand_from open" -l tab -xa 'mixer patchbay hardware log'
complete -c points -n "__fish_seen_subcommand_from hw hardware" -l json -d 'JSON output'
complete -c points -n "__fish_seen_subcommand_from vol mute pick next" -l input -d 'the mic'
complete -c points -n "__fish_seen_subcommand_from vol mute" -l quiet -d 'no pop-up'
complete -c points -n "__fish_seen_subcommand_from ls status doctor why" -l json -d 'JSON output'
complete -c points -n "__fish_seen_subcommand_from move" -a default
complete -c points -n "__fish_seen_subcommand_from listen" -a on
complete -c points -n "__fish_seen_subcommand_from listen" -a off
complete -c points -n "__fish_seen_subcommand_from rules" -a test
complete -c points -n "__fish_seen_subcommand_from muted" -l json
