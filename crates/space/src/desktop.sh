# Shows programs of a space that have windows. The app runs this as root of the space, in a terminal that it shows until
# the picture is there. It may only use what every Linux has.
#
# desktop NUMBER SIZE DOTS SPACE USER KIND [COMMAND]...
#
# NUMBER is that of the display, SIZE its width and height, and DOTS how many of them make an inch. KIND is small, full,
# own or alone, and the last two have a command.
number=$1 size=$2 dots=$3 space=$4 user=$5 kind=$6
shift 6
sockets=/tmp/.X11-unix

has() { command -v "$1" >/dev/null 2>&1; }
say() { printf '\033[1m%s\033[0m\n' "$*"; }

for manager in apt-get apk pacman dnf zypper xbps-install none; do
	has $manager && break
done

# What the packages are called here.
names() {
	case $manager-$1 in
	apt-get-server) echo tigervnc-standalone-server dbus-x11 fonts-dejavu-core ;;
	apt-get-small) echo icewm xterm pcmanfm ;;
	apt-get-full) echo xfce4 xfce4-terminal adwaita-icon-theme librsvg2-common ;;
	apk-server) echo tigervnc dbus dbus-x11 font-dejavu ;;
	apk-small) echo icewm xterm pcmanfm ;;
	apk-full) echo xfce4 xfce4-terminal thunar adwaita-icon-theme ;;
	pacman-server) echo tigervnc dbus ttf-dejavu ;;
	pacman-small) echo icewm xterm pcmanfm ;;
	pacman-full) echo xfce4 xfce4-terminal ;;
	dnf-server) echo tigervnc-server-minimal dbus-daemon dbus-x11 dejavu-sans-fonts dejavu-sans-mono-fonts ;;
	dnf-small) echo icewm xterm pcmanfm ;;
	dnf-full) echo xfce4-session xfwm4 xfce4-panel xfce4-settings xfdesktop thunar xfce4-terminal ;;
	zypper-server) echo xorg-x11-Xvnc dbus-1-daemon dejavu-fonts ;;
	zypper-small) echo icewm-default xterm pcmanfm ;;
	zypper-full) echo xfce4-session xfwm4 xfce4-panel xfce4-settings xfdesktop thunar xfce4-terminal ;;
	xbps-install-server) echo tigervnc dbus dbus-x11 dejavu-fonts-ttf ;;
	xbps-install-small) echo icewm xterm pcmanfm ;;
	xbps-install-full) echo xfce4 xfce4-terminal ;;
	esac
}

install() {
	case $manager in
	apt-get)
		export DEBIAN_FRONTEND=noninteractive
		apt-get update && apt-get install -y --no-install-recommends "$@"
		;;
	apk) apk add --no-cache "$@" ;;
	pacman)
		# It would keep all that it downloads.
		downloads=$(mktemp -d) && chmod 755 "$downloads"
		pacman -Syu --noconfirm --needed --cachedir "$downloads" "$@"
		rm -rf "$downloads"
		;;
	dnf) dnf install -y --setopt=install_weak_deps=False "$@" ;;
	zypper) zypper --non-interactive install --no-recommends "$@" ;;
	xbps-install) xbps-install -Syu xbps && xbps-install -Sy "$@" ;;
	esac
}

# Writes a picture for IceWM: a pattern of ten by ten dots, each of them twice as large, in the middle of a button. Title
# buttons have it twice, the second time for when they are pressed, and only work where they are not transparent.
draw() {
	pattern=$(cat)
	wide=$2 high=$3 times=$4 ground=${5:-None}
	side=$(printf "%$(((wide - 20) / 2))s" '' | tr ' ' .)
	blank=$(printf "%${wide}s" '' | tr ' ' .)
	{
		echo '/* XPM */ static char *picture[] = {'
		echo "\"$wide $((high * times)) 2 1\", \". c $ground\", \"X c #ecf2fc\","
		while [ "$times" -gt 0 ]; do
			lines=$(((high - 20) / 2))
			while [ $lines -gt 0 ]; do echo "\"$blank\"," && lines=$((lines - 1)); done
			echo "$pattern" | sed "s/./&&/g; s/.*/\"$side&$side\",/; p"
			lines=$(((high - 20) / 2))
			while [ $lines -gt 0 ]; do echo "\"$blank\"," && lines=$((lines - 1)); done
			times=$((times - 1))
		done
		echo '};'
	} >"$1"
}

# Makes the small desktop one for fingers, and in the colours of the app. Only once, so that whoever changes it later
# keeps what they chose.
dress() {
	themes=/usr/share/icewm/themes
	# It is another folder with almost every Linux.
	settings=$(icewm --directories 2>/dev/null | sed -n 's/^CFGDIR=//p')
	: "${settings:=/etc/icewm}"
	[ -d $themes ] && [ ! -e $settings/preferences ] || return 0
	mkdir -p $themes/EmuPilot/taskbar $settings
	for state in A I; do
		[ $state = A ] && ground='#223046' || ground='#161f2d'
		draw $themes/EmuPilot/close$state.xpm 44 36 2 "$ground" <<-'END'
			X........X
			.X......X.
			..X....X..
			...X..X...
			....XX....
			....XX....
			...X..X...
			..X....X..
			.X......X.
			X........X
		END
		draw $themes/EmuPilot/maximize$state.xpm 44 36 2 "$ground" <<-'END'
			XXXXXXXXXX
			X........X
			X........X
			X........X
			X........X
			X........X
			X........X
			X........X
			X........X
			XXXXXXXXXX
		END
		draw $themes/EmuPilot/restore$state.xpm 44 36 2 "$ground" <<-'END'
			..XXXXXXXX
			..X......X
			XXXXXXXX.X
			X......X.X
			X......X.X
			X......X.X
			X......X.X
			X......XXX
			X......X..
			XXXXXXXX..
		END
		draw $themes/EmuPilot/minimize$state.xpm 44 36 2 "$ground" <<-'END'
			..........
			..........
			..........
			..........
			..........
			..........
			..........
			..........
			..........
			XXXXXXXXXX
		END
	done
	draw $themes/EmuPilot/taskbar/start.xpm 52 40 1 <<-'END'
		..........
		XXXXXXXXXX
		..........
		..........
		XXXXXXXXXX
		..........
		..........
		XXXXXXXXXX
		..........
		..........
	END
	draw $themes/EmuPilot/taskbar/windows.xpm 44 40 1 <<-'END'
		XXXXXXX...
		X.....X...
		X.....X...
		X..XXXXXXX
		X..X.....X
		X..X.....X
		XXXX.....X
		...X.....X
		...X.....X
		...XXXXXXX
	END
	cat >$themes/EmuPilot/default.theme <<-'END'
		ThemeDescription="EmuPilot"
		Look=flat
		BorderSizeX=2
		BorderSizeY=2
		DlgBorderSizeX=2
		DlgBorderSizeY=2
		CornerSizeX=24
		CornerSizeY=24
		TitleBarHeight=36
		TitleBarJustify=0
		TitleButtonsLeft=""
		TitleButtonsRight="xmi"
		TitleFontNameXft="sans-serif:size=11"
		MenuFontNameXft="sans-serif:size=12"
		StatusFontNameXft="sans-serif:size=11"
		QuickSwitchFontNameXft="sans-serif:size=12"
		NormalButtonFontNameXft="sans-serif:size=11"
		ActiveButtonFontNameXft="sans-serif:size=11"
		ToolButtonFontNameXft="sans-serif:size=11"
		NormalTaskBarFontNameXft="sans-serif:size=11"
		ActiveTaskBarFontNameXft="sans-serif:size=11"
		MinimizedWindowFontNameXft="sans-serif:size=11"
		ListBoxFontNameXft="sans-serif:size=11"
		ToolTipFontNameXft="sans-serif:size=11"
		ClockFontNameXft="sans-serif:size=11"
		InputFontNameXft="monospace:size=11"
		LabelFontNameXft="sans-serif:size=11"
		DesktopBackgroundColor="rgb:0C/10/18"
		ColorActiveBorder="rgb:22/30/46"
		ColorNormalBorder="rgb:16/1F/2D"
		ColorActiveTitleBar="rgb:22/30/46"
		ColorNormalTitleBar="rgb:16/1F/2D"
		ColorActiveTitleBarText="rgb:EC/F2/FC"
		ColorNormalTitleBarText="rgb:9F/B0/C6"
		ColorActiveTitleButton="rgb:22/30/46"
		ColorNormalTitleButton="rgb:22/30/46"
		ColorNormalMenu="rgb:16/1F/2D"
		ColorActiveMenuItem="rgb:2B/3A/52"
		ColorActiveMenuItemText="rgb:68/E6/C0"
		ColorNormalMenuItemText="rgb:EC/F2/FC"
		ColorDisabledMenuItemText="rgb:9F/B0/C6"
		ColorDisabledMenuItemShadow="rgb:16/1F/2D"
		ColorDefaultTaskBar="rgb:16/1F/2D"
		ColorNormalTaskBarApp="rgb:16/1F/2D"
		ColorNormalTaskBarAppText="rgb:9F/B0/C6"
		ColorActiveTaskBarApp="rgb:2B/3A/52"
		ColorActiveTaskBarAppText="rgb:EC/F2/FC"
		ColorMinimizedTaskBarApp="rgb:0C/10/18"
		ColorMinimizedTaskBarAppText="rgb:9F/B0/C6"
		ColorNormalButton="rgb:22/30/46"
		ColorNormalButtonText="rgb:EC/F2/FC"
		ColorActiveButton="rgb:2B/3A/52"
		ColorActiveButtonText="rgb:68/E6/C0"
		ColorToolButton="rgb:16/1F/2D"
		ColorToolButtonText="rgb:EC/F2/FC"
		ColorClock="rgb:16/1F/2D"
		ColorClockText="rgb:EC/F2/FC"
		ColorDialog="rgb:16/1F/2D"
		ColorLabel="rgb:16/1F/2D"
		ColorLabelText="rgb:EC/F2/FC"
		ColorInput="rgb:0C/10/18"
		ColorInputText="rgb:EC/F2/FC"
		ColorListBox="rgb:0C/10/18"
		ColorListBoxText="rgb:EC/F2/FC"
		ColorListBoxSelection="rgb:2B/3A/52"
		ColorListBoxSelectionText="rgb:68/E6/C0"
		ColorScrollBar="rgb:16/1F/2D"
		ColorScrollBarSlider="rgb:2B/3A/52"
		ColorScrollBarButton="rgb:22/30/46"
		ColorToolTip="rgb:22/30/46"
		ColorToolTipText="rgb:EC/F2/FC"
		ColorMoveSizeStatus="rgb:22/30/46"
		ColorMoveSizeStatusText="rgb:EC/F2/FC"
		ColorQuickSwitch="rgb:16/1F/2D"
		ColorQuickSwitchText="rgb:EC/F2/FC"
		ColorQuickSwitchActive="rgb:2B/3A/52"
	END
	echo 'Theme="EmuPilot/default.theme"' >$settings/theme
	cat >$settings/preferences <<-'END'
		TaskBarShowCPUStatus=0
		TaskBarShowMEMStatus=0
		TaskBarShowNetStatus=0
		TaskBarShowMailboxStatus=0
		TaskBarShowAPMStatus=0
		TaskBarShowAPMAuto=0
		TaskBarShowWorkspaces=0
		TaskBarShowShowDesktopButton=0
		ShowTaskBar=1
		TimeFormat="%H:%M"
		DateFormat="%A, %x"
		MenuIconSize=32
		SmallIconSize=24
		LargeIconSize=32
		SmartPlacement=1
		CenterTransientsOnOwner=1
		OpaqueMove=1
		OpaqueResize=1
		ShowPopupsAbovePointer=0
		ToolTipTime=1500
	END
}

wanted=
has Xvnc && has dbus-run-session || wanted=$(names server)
case $kind in
small) first=icewm-session ;;
full) first=startxfce4 ;;
*) first=$1 ;;
esac
case $kind in small | full) has $first || wanted="$wanted $(names "$kind")" ;; esac
if [ -n "$wanted" ]; then
	if [ $manager = none ]; then
		say "There is no package manager here that this knows. Install TigerVNC and a desktop, and try again."
		exit 1
	fi
	say "Installing what a desktop needs. This happens once."
	# If one of them has another name by now, the others are still worth having.
	# shellcheck disable=SC2086
	install $wanted || for package in $wanted; do install "$package"; done
	[ "$kind" != small ] || dress
fi
# What counts is what is there. A package that has another name somewhere does not matter if it is not needed.
if ! has Xvnc || ! has "$first"; then
	say "This cannot start, because ${first:-the program} or TigerVNC is missing. Is there a connection to the internet?"
	exit 1
fi
case $kind in small | full) set -- "$first" ;; esac

# Sessions meet there, and only root may make it.
mkdir -p /tmp/.ICE-unix && chmod 1777 /tmp/.ICE-unix

# The picture goes only through a socket that other apps cannot reach. Without a port for the network, because nobody is
# asked for a password there.
say "Starting."
rm -f "/tmp/.X$number-lock"
Xvnc ":$number" -geometry "$size" -depth 24 -dpi "$dots" -desktop "$space" -SecurityTypes None -AlwaysShared \
	-rfbport -1 -rfbunixpath "$sockets/V$number" -rfbunixmode 0600 -SendPrimary=0 -MaxCutText 4194304 \
	-RawKeyboard=1 -ac -nolisten tcp -nolisten local &
server=$!
trap 'kill $server 2>/dev/null' EXIT
trap 'exit 129' HUP
trap 'exit 130' INT
trap 'exit 143' TERM

# The app looks at it first, and says how large letters are.
tries=0
until [ -e "$sockets/$number.ready" ]; do
	kill -0 $server 2>/dev/null || exit 1
	tries=$((tries + 1))
	[ $tries -lt 100 ] || break
	sleep 0.1
done

# Programs that are started later belong to the same session.
# shellcheck disable=SC2016
session='
number=$1
shift
{
	echo "XDG_RUNTIME_DIR=$XDG_RUNTIME_DIR"
	[ -z "$DBUS_SESSION_BUS_ADDRESS" ] || echo "DBUS_SESSION_BUS_ADDRESS=$DBUS_SESSION_BUS_ADDRESS"
} >"/tmp/.X11-unix/$number.env"
exec "$@"
'
# shellcheck disable=SC2016
login='
XDG_RUNTIME_DIR=/tmp/run-$(id -u)
export XDG_RUNTIME_DIR
mkdir -p "$XDG_RUNTIME_DIR" && chmod 700 "$XDG_RUNTIME_DIR"
cd
if command -v dbus-run-session >/dev/null 2>&1; then exec dbus-run-session -- /bin/sh -c "$@"; fi
exec /bin/sh -c "$@"
'
has dbus-uuidgen && dbus-uuidgen --ensure
export DISPLAY=":$number"
set -- /bin/sh -c "$login" login "$session" session "$number" "$@"
[ "$user" = root ] || set -- on -u "$user" "$space" "$@"
"$@"
result=$?

# Some programs leave their window to another one that they started. The app knows whether there still is one.
while [ "$kind" = alone ] && [ -e "$sockets/$number.busy" ] && kill -0 $server 2>/dev/null; do
	sleep 1
done
exit $result
