//! Desktop integration files written by `cargo xtask install`.

pub(crate) const APP_ID: &str = "org.drake.Drake";

/// The launcher entry; `{exe}` becomes the absolute path of the installed `drake`,
/// because launchers hide entries whose `Exec` is not on their own `PATH`.
pub(crate) const DESKTOP_ENTRY: &str = "[Desktop Entry]
Type=Application
Version=1.0
Name=Drake
GenericName=File Manager
Comment=Wayland-native file manager
Exec={exe} %f
Icon=org.drake.Drake
Terminal=false
Categories=System;FileManager;FileTools;GTK;
Keywords=files;file manager;explorer;folders;
MimeType=inode/directory;
StartupNotify=true
StartupWMClass=org.drake.Drake
";

/// D-Bus activation of Drake as the `org.freedesktop.FileManager1` provider ("show in
/// folder" from browsers and file choosers). The per-user services directory takes
/// precedence over system-wide providers of the same name.
pub(crate) const FILE_MANAGER1_SERVICE: &str = "[D-BUS Service]
Name=org.freedesktop.FileManager1
Exec={exe} --file-manager1
";

/// The scalable application icon. On Wayland the window icon comes from the desktop
/// entry whose name matches the GTK app id, so installing both gives Drake its icon.
pub(crate) const ICON_SVG: &str = r##"<?xml version="1.0" encoding="UTF-8"?>
<svg xmlns="http://www.w3.org/2000/svg" width="512" height="512" viewBox="0 0 512 512">
  <title>Drake</title>
  <g transform="translate(76,92) scale(2.975)">
    <g transform="translate(-57.147416,-105.4359)">
      <path fill="#000000" d="m 114.05817,105.43593 -52.26556,90.42136 -4.645194,2.67736 4.557344,7.88117 -5.16e-4,0.001 105.571866,5.2e-4 10.87117,-19.16472 -9.40976,-5.39812 -44.17612,-76.4186 z m 0.75861,13.38678 c 14.76198,25.47197 44.27068,76.43797 44.27068,76.43797 0,0 -1.41764,0.38045 -2.11873,0.55733 -0.75787,0.19122 -1.51593,0.3804 -2.2748,0.56379 -0.75792,0.18453 -1.51583,0.36325 -2.27376,0.53434 -0.75788,0.17222 -1.51589,0.33659 -2.2748,0.49093 -0.75788,0.15542 -1.51589,0.30093 -2.27376,0.43511 -0.75788,0.13419 -1.51589,0.2573 -2.27377,0.3669 -0.7589,0.1107 -1.51641,0.20753 -2.27428,0.29043 -0.75793,0.0828 -1.51584,0.15238 -2.27376,0.20618 -0.75788,0.0537 -1.51693,0.0928 -2.2748,0.11628 -0.7579,0.0235 -1.51587,0.0302 -2.27376,0.0232 -0.75788,-0.008 -1.51693,-0.0312 -2.2748,-0.0703 -0.75792,-0.038 -1.51533,-0.093 -2.27324,-0.16123 -0.75787,-0.0693 -1.51588,-0.15168 -2.2748,-0.24908 -0.75788,-0.0962 -1.51589,-0.2072 -2.27376,-0.33021 -0.7579,-0.12188 -1.51589,-0.25719 -2.27376,-0.40256 -0.75894,-0.14427 -1.51693,-0.29967 -2.2748,-0.46406 -0.75793,-0.16326 -1.51584,-0.33527 -2.27376,-0.51418 -0.75888,-0.17781 -1.51641,-0.36248 -2.27428,-0.55035 -0.75788,-0.18898 -1.51588,-0.38016 -2.27377,-0.57361 -0.30686,-0.0783 -0.94387,-0.24133 -0.94387,-0.24133 0,0 -2.86177,-0.67296 -3.60469,-0.85473 -0.7579,-0.18544 -1.51536,-0.36754 -2.27428,-0.54415 -0.75787,-0.1755 -1.51588,-0.34523 -2.27376,-0.50746 -0.75788,-0.16116 -1.51586,-0.31488 -2.27376,-0.45837 -0.75887,-0.14349 -1.51693,-0.27598 -2.2748,-0.39739 -0.75793,-0.1203 -1.51588,-0.22947 -2.27376,-0.32557 -0.758942,-0.0949 -1.516602,-0.17764 -2.274294,-0.24494 -0.7581,-0.0685 -1.51618,-0.1215 -2.27428,-0.1602 -0.757993,-0.0377 -1.516308,-0.0612 -2.27428,-0.0682 -0.758086,-0.008 -1.515692,5e-5 -2.273763,0.0232 -0.758022,0.022 -1.516307,0.0606 -2.274279,0.11369 -0.758094,0.0541 -1.516185,0.12142 -2.27428,0.20412 -0.757997,0.0817 -1.515767,0.17759 -2.273763,0.28577 -0.758095,0.10927 -1.516185,0.23083 -2.27428,0.36329 -0.757997,0.13245 -1.516259,0.276 -2.27428,0.42943 -0.758094,0.15232 -1.516186,0.31424 -2.27428,0.48421 -0.757997,0.16888 -1.515766,0.34558 -2.273763,0.52658 -0.758095,0.18213 -1.516184,0.36884 -2.274279,0.55759 -0.751753,0.18718 -2.239657,0.53821 -2.239657,0.53821 0,0 29.492598,-50.96295 44.230908,-76.43074 z"/>
    </g>
  </g>
</svg>
"##;

/// The per-user service that keeps `draked` running for the graphical session.
pub(crate) const DRAKED_SERVICE: &str = "[Unit]
Description=Drake file manager daemon
After=graphical-session.target
PartOf=graphical-session.target

[Service]
Type=simple
ExecStart=%h/.local/bin/draked
Restart=on-failure
RestartSec=2
# A stop cancels the jobs draked holds: up to their grace (jobs.shutdown_grace_secs,
# 30 s by default), then a kill and a second for the helpers to exit.
TimeoutStopSec=60

[Install]
WantedBy=graphical-session.target
";
