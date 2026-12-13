# bash completion for nix-pr-patches

# The managed patch inputs of ./flake.nix, as `--pre`/`--post` targets.
_nix_pr_patches_inputs() {
  command nix-pr-patches list 2>/dev/null | awk '/^nixpkgs-patch-/ { print $1 }'
}

_nix_pr_patches() {
  local cur=${COMP_WORDS[COMP_CWORD]}
  local prev=${COMP_WORDS[COMP_CWORD-1]}

  case $prev in
    --pre | --post)
      COMPREPLY=($(compgen -W "$(_nix_pr_patches_inputs)" -- "$cur"))
      return
      ;;
  esac

  if ((COMP_CWORD == 1)); then
    COMPREPLY=($(compgen -W "list trim" -- "$cur"))
    return
  fi

  # `list` and `trim` take no arguments; anything else is `<PR> [NAME] [flags]`
  case ${COMP_WORDS[1]} in
    list | trim) return ;;
  esac

  local flags=() flag word used
  for flag in --pre --post; do
    used=
    for word in "${COMP_WORDS[@]:1:COMP_CWORD-1}"; do
      [[ $word == "$flag" ]] && used=1
    done
    [[ -z $used ]] && flags+=("$flag")
  done
  COMPREPLY=($(compgen -W "${flags[*]}" -- "$cur"))
}

complete -F _nix_pr_patches nix-pr-patches
