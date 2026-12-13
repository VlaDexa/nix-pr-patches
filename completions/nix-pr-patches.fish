# fish completion for nix-pr-patches

# The managed patch inputs of ./flake.nix, as `--pre`/`--post` targets.
function __nix_pr_patches_inputs
    command nix-pr-patches list 2>/dev/null |
        awk '/^nixpkgs-patch-/ { print $1 "\t" ($2 == "-" ? "patch" : "PR " $2) }'
end

# Whether the command line is `nix-pr-patches <PR> ...` (adding a patch).
function __nix_pr_patches_adding
    set -l tokens (commandline -opc)
    test (count $tokens) -ge 2; and string match -qr '^[0-9]+$' -- $tokens[2]
end

complete -c nix-pr-patches -f

complete -c nix-pr-patches -n __fish_is_first_arg -a list -d 'List patch inputs in application order'
complete -c nix-pr-patches -n __fish_is_first_arg -a trim -d 'Remove patch inputs merged into nixpkgs'

complete -c nix-pr-patches -n '__fish_prev_arg_in --pre --post' -a '(__nix_pr_patches_inputs)'
complete -c nix-pr-patches -n '__nix_pr_patches_adding; and not __fish_prev_arg_in --pre --post; and not __fish_seen_argument -l pre' \
    -l pre -d 'Apply the new patch before an input'
complete -c nix-pr-patches -n '__nix_pr_patches_adding; and not __fish_prev_arg_in --pre --post; and not __fish_seen_argument -l post' \
    -l post -d 'Apply the new patch after an input'
