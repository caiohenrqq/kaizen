# Runs a command under two Claude processes with a shell between them.
# "claude" beside this script is a copy of the shell. Each level waits, so none is replaced by exec.
level=$1
shift
case $level in
    outer) sh "$0" shell "$@" ;;
    shell) "${0%/*}/claude" "$0" inner "$@" ;;
    inner) "$@" ;;
esac
exit $?
