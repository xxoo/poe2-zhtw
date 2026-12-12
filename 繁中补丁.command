#!/bin/zsh
# Run the local tool from the Steam game directory regardless of Finder's cwd.
set -u
cd -- "${0:A:h}" || exit 1
./poe2-zhtw menu
result=$?
if [[ -t 0 ]]; then
    printf '\n按回车键关闭此窗口…'
    IFS= read -r ignored
fi
exit "$result"
