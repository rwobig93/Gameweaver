# Minimal gameweaver-server package for the helper's real rpm check. Its /usr/bin/gw-server
# only prints its version, like the real binary's "version" subcommand.
#
# rpmbuild -bb --define "pkg_version 1.2.0" --define "_topdir $PWD/rpmbuild" gameweaver-server.spec
# For the helper package: --define "pkg_name gameweaver-update-helper".

%{!?pkg_name: %global pkg_name gameweaver-server}

Name:           %{pkg_name}
Version:        %{pkg_version}
Release:        1
Summary:        Throwaway package for the update helper checks
License:        MIT
BuildArch:      noarch

%description
Throwaway package for the update helper checks.

%install
mkdir -p %{buildroot}/usr/bin
%if "%{pkg_name}" == "gameweaver-server"
printf '#!/bin/sh\necho "gw-server %{version}"\n' > %{buildroot}/usr/bin/gw-server
chmod 0755 %{buildroot}/usr/bin/gw-server
%else
printf '#!/bin/sh\necho "gw-update-helper %{version}"\n' > %{buildroot}/usr/bin/gw-update-helper-probe
chmod 0755 %{buildroot}/usr/bin/gw-update-helper-probe
%endif

%files
%if "%{pkg_name}" == "gameweaver-server"
/usr/bin/gw-server
%else
/usr/bin/gw-update-helper-probe
%endif
