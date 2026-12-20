# The caller stages on the same volume and waits for the previous PID.
launch() { /usr/bin/open -n "$1"; }
replace() {
    local app="$1" stage="$2"
    [[ -d "$app" && ! -L "$app" && -d "$stage/Pitergram.app" ]] || return 1
    mv "$app" "$stage/previous.app" || { launch "$app"; return 1; }
    if mv "$stage/Pitergram.app" "$app"; then
        if launch "$app"; then
            rm -rf "$stage/previous.app"
            rmdir "$stage"
            return 0
        fi
        mv "$app" "$stage/rejected.app" || return 1
    fi
    mv "$stage/previous.app" "$app" && launch "$app"
    return 1
}
