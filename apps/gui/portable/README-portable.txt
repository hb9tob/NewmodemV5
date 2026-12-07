NewModem V5 - version portable Windows
======================================

Decompresse ce zip ou tu veux (ex: D:\NewModemV5\, ou une cle USB).
Aucune installation, aucune modification du registre. Les parametres,
les fichiers recus, les journaux et les logos restent dans le sous-dossier
"data\" cree au premier lancement, a cote de l'executable.

Pour deplacer ou archiver une instance, copie simplement le dossier
entier : tu emportes ton historique avec toi.

Lancement
---------
Double-clique v5-modem-gui.exe.

Prerequis
---------
WebView2 Runtime (composant Microsoft Edge) :
- Windows 11 et Windows 10 >= 1803 : deja installe.
- Versions plus anciennes : installeur "Evergreen Bootstrapper" sur
  https://developer.microsoft.com/microsoft-edge/webview2/

Rien d'autre a installer (pas de Visual C++ Redistributable).
SDRplay : l'API SDRplay doit etre installee separement, comme pour la
version installee.

Contenu du dossier
------------------
v5-modem-gui.exe       Interface graphique (point d'entree)
v5-modem.exe           Modem en ligne de commande (optionnel)
rtlsdr.dll             Pilote RTL-SDR
portable.txt           Marqueur du mode portable - ne pas supprimer,
                       sinon les donnees vont a nouveau sous %APPDATA%
README-portable.txt    Ce fichier
data\                  Cree au premier lancement :
  settings.json        Parametres
  rx\                  Fichiers et images recus
  journals\            Journaux du modem
  overlays\            Logos importes

Desinstallation
---------------
Supprime le dossier. Seul le cache WebView2 reste sous
%LOCALAPPDATA%\org.hb9tob.newmodem-v5 (peut etre supprime aussi).
