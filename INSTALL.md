# Installer NewModem V5 — le guide pas à pas

Ce guide est fait pour ceux qui ne sont pas à l'aise avec l'informatique.
Suivez les étapes dans l'ordre, sans en sauter.

Tous les fichiers se téléchargent sur la page des versions :
**<https://github.com/hb9tob/NewmodemV5/releases/latest>**

Descendez jusqu'à la rubrique **Assets** : c'est la liste des fichiers.
Le numéro (par exemple `5.9.1`) change à chaque nouvelle version ; prenez
toujours la plus récente.

> **Important** : les deux stations doivent avoir NewModem **V5**. L'ancien
> NewModem (versions 0.x) ne peut pas parler avec V5.

---

## Windows 10 / 11 — deux façons de faire

| | Installateur | Version portable |
|---|---|---|
| Fichier | `newmodem-v5_…_x64-setup.exe` | `newmodem-v5-portable-….zip` |
| Installation | oui, avec raccourci dans le menu Démarrer | non, on décompresse et c'est prêt |
| Droits administrateur | non | non |
| Si l'installateur refuse de démarrer | — | **à essayer** |

Les deux fonctionnent exactement de la même façon une fois lancées.
Commencez par l'installateur ; si ça bloque, prenez la version portable.

### A. Avec l'installateur

1. Sur la page des versions, cliquez sur `newmodem-v5_…_x64-setup.exe`.
2. **Le navigateur peut se méfier du fichier.**
   - *Edge* affiche « … n'est pas fréquemment téléchargé » : cliquez sur les
     **…** à côté du message → **Conserver** → **Afficher plus** →
     **Conserver quand même**.
   - *Chrome / Firefox* : choisissez **Conserver** ou **Autoriser** si on vous
     le demande.
3. Ouvrez le dossier **Téléchargements** et double-cliquez sur le fichier.
4. **Écran bleu « Windows a protégé votre ordinateur »** : c'est normal, le
   logiciel est gratuit et n'a pas de signature payante. Cliquez sur
   **Informations complémentaires** (petit texte souligné), puis sur le bouton
   **Exécuter quand même**.
5. Suivez l'installation : **Suivant**, **Installer**, **Terminer**.
6. NewModem V5 se trouve ensuite dans le **menu Démarrer** (tapez
   `newmodem`).

### B. Avec la version portable (sans installation)

1. Sur la page des versions, cliquez sur `newmodem-v5-portable-….zip`.
2. **Avant d'ouvrir le zip — débloquez-le** (sinon Windows bloquera le
   programme une fois sorti du zip) :
   clic droit sur le fichier zip → **Propriétés** → en bas, cochez
   **Débloquer** → **OK**.
   *(Si la case n'apparaît pas, il n'y a rien à faire.)*
3. Clic droit sur le zip → **Extraire tout…** → choisissez un dossier
   facile à retrouver, par exemple `C:\NewModemV5` ou le Bureau →
   **Extraire**.
4. Dans le dossier extrait, double-cliquez sur **`v5-modem-gui.exe`**.
   Si l'écran bleu « Windows a protégé votre ordinateur » apparaît, faites
   comme au point 4 ci-dessus.
5. Pour l'avoir sous la main : clic droit sur `v5-modem-gui.exe` →
   **Afficher d'autres options** → **Envoyer vers** → **Bureau (créer un
   raccourci)**.

Tout ce que le programme enregistre (réglages, images reçues) reste dans le
sous-dossier `data` à côté du programme. Pour désinstaller : supprimez le
dossier. **Ne supprimez pas** le fichier `portable.txt`.

### Ça ne démarre toujours pas ?

- **Rien ne se passe, ou une fenêtre « Contrôle intelligent des
  applications a bloqué… » sans bouton pour continuer** : c'est une
  protection de Windows 11 qui bloque tous les logiciels non signés. On ne
  peut pas la contourner pour un seul programme. Elle se règle dans
  *Sécurité Windows → Contrôle des applications et du navigateur →
  Paramètres du Contrôle intelligent des applications*. Attention : sur
  certaines versions de Windows, une fois désactivée, elle ne peut plus être
  réactivée sans réinstaller Windows.
  Demandez conseil si vous hésitez.
- **L'antivirus supprime ou met le fichier en quarantaine** : restaurez-le
  depuis l'antivirus et ajoutez une exception pour le dossier du programme.
- **Une fenêtre vide ou blanche** : il manque le composant « WebView2 » de
  Microsoft (déjà présent sur Windows 11 et sur Windows 10 à jour).
  Installez-le depuis
  <https://developer.microsoft.com/microsoft-edge/webview2/> (bouton
  *Evergreen Bootstrapper*), puis relancez.
- Toujours bloqué ? Écrivez-nous avec une **capture d'écran** du message.

### Dernier réglage : la carte son en 48 kHz

Si le bouton **Démarrer** reste grisé dans le programme, la carte son
(SignaLink, DigiRig, …) est réglée en 44,1 kHz dans Windows. Il faut la
passer en 48 kHz, une seule fois :
voir [Carte son sous Windows](README.md#-carte-son-sous-windows--vérifier-le-format-à-48-khz)
dans le README.

---

## Linux (PC) — Debian, Ubuntu, Mint

1. Téléchargez `newmodem-v5_…_amd64.deb`.
2. Ouvrez un terminal dans le dossier **Téléchargements** et tapez (le
   numéro doit correspondre à votre fichier) :

   ```bash
   sudo apt install ./newmodem-v5_5.9.1_amd64.deb
   ```

3. Le programme apparaît dans le menu des applications (*newmodem-v5*).

Autres distributions (Arch, Fedora…) : téléchargez le fichier `.AppImage`,
clic droit → *Propriétés* → *Permissions* → cochez **Autoriser l'exécution**
(ou `chmod +x` dans un terminal), puis double-cliquez dessus.

Ou bien le fichier `.flatpak` (toutes distributions où Flatpak est installé) :

```bash
flatpak install --user ./NewModemV5_5.9.1_x86_64.flatpak
flatpak run io.github.hb9tob.NewModemV5
```

Le runtime GNOME est téléchargé depuis Flathub à la première installation.
Pour la clé RTL-SDR, les règles udev doivent être installées sur la machine
elle-même (paquet `rtl-sdr`). **Le Flatpak ne gère pas le SDRplay** : pour un
SDRplay, prenez le `.deb` ou l'AppImage. Avec Flatpak, les réglages sont
rangés dans `~/.var/app/io.github.hb9tob.NewModemV5/` : ils sont séparés de
ceux du `.deb`.

## Raspberry Pi (Raspberry Pi OS 64 bits)

1. Téléchargez `newmodem-v5_…_arm64.deb`.
2. Dans un terminal, dans le dossier **Téléchargements** :

   ```bash
   sudo apt install ./newmodem-v5_5.9.1_arm64.deb
   ```

Il faut la version **64 bits** de Raspberry Pi OS (la version 32 bits ne
convient pas).

---

## Le TNC pour Winlink : un second programme

Pour échanger du courrier Winlink en FM, il y a un programme à part,
**NewModem V5 TNC**. Il s'installe séparément du modem d'images : vous pouvez
avoir l'un, l'autre ou les deux.

1. Téléchargez `newmodem-v5-tnc_…_x64-setup.exe` (Windows) et installez-le
   comme ci-dessus. Il se trouve ensuite dans le menu Démarrer
   (*newmodem-v5-tnc*). Sous Linux : `newmodem-v5-tnc_…_amd64.deb`
   (`sudo apt install ./newmodem-v5-tnc_…_amd64.deb`), l'AppImage
   `newmodem-v5-tnc_…_amd64.AppImage` ou le Flatpak
   `NewModemV5-TNC_…_x86_64.flatpak`
   (`flatpak run io.github.hb9tob.NewModemV5.TNC`).
2. Dans **Réglages** : choisissez les deux cartes son de la radio et le port
   COM du PTT, puis essayez **Test PTT**.
3. Dans **Pat** ou **Winlink Express**, choisissez VARA FM, avec le port TCP
   **8300**. L'autre station doit avoir le même TNC : il ne parle pas aux
   modems VARA.
4. **Si l'entrée son de Windows a « Voice Clarity » ou d'autres
   améliorations audio, désactivez-les** : elles abîment le signal.
5. Certains relais retombent après une émission courte : réglez alors
   **Ouvrir le relais à l'appel**, par exemple à 6 s. Sinon laissez 0.

Ne faites pas tourner les deux programmes en même temps sur la même carte son.
Les détails sont dans [docs/TNC.md](docs/TNC.md) (en anglais).

---

## Aller sur QO-100 : changer de mode

Au premier lancement, le programme est en mode **FM** (relais). Pour le
satellite QO-100 :

1. Ouvrez l'onglet **Paramètres**.
2. Dans **Famille de canal**, choisissez **QO-100 (transpondeur NB, USB)**.
3. Choisissez ensuite les périphériques RX et TX : chaque mode a ses propres
   réglages.

Avec un récepteur SDR, le programme trouve une station jusqu'à 2 kHz de part
et d'autre de l'accord, avec la **Bande** sur **7 kHz** dans l'onglet
**Radio**. C'est le réglage de départ ; si vous aviez déjà des réglages QO-100,
ils sont conservés et il faut choisir 7 kHz vous-même. Le décalage RX suit la
bande (2200 Hz en 7 kHz, 1300 Hz en 5,5 kHz, aucun jusqu'à 3,6 kHz) : il est
affiché, il ne se règle plus.

Pour revenir sur les relais, remettez **FM (relais NBFM)**. Les deux stations
doivent être dans le même mode, sinon rien n'est décodé. La suite est dans le
[README](README.md#mode-qo-100).

---

## Mettre à jour

- **Installateur Windows / Linux / Pi** : installez simplement la nouvelle
  version par-dessus l'ancienne. Les réglages sont conservés.
- **Version portable** : extrayez la nouvelle version dans un nouveau
  dossier, puis copiez-y le sous-dossier `data` de l'ancienne pour garder
  vos réglages et vos images.
