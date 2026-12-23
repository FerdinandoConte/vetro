# Guida a Vetro — per te

Questa pagina spiega, passo per passo, cosa stai costruendo e cosa devi fare tu. Se ti perdi, torna qui.

---

## 1. Vetro in una frase

Vetro trasforma il tuo tablet in un **secondo schermo** per il PC: lo colleghi (con il cavo o in Wi-Fi) e Windows lo vede come un monitor vero, a 120 Hz, con touch e penna.

Il codice lo scrivono gli agenti di Claude. **Tu fai tre cose:** dai il via a ogni tappa, fai le prove fisiche (cavo, penna, fotocamera) e dici "ok" alla fine di ogni tappa.

---

## 2. I file che contano

| File | Cosa c'è dentro | Quando leggerlo |
|---|---|---|
| `docs/it/GUIDA.md` | Questa guida | Ogni volta che non sai cosa fare |
| `ROADMAP.md` | L'elenco di tutte le tappe, dall'inizio alla fine | Per vedere il quadro completo |
| `docs/milestones/M0.md`, `M1.md`… | Cosa si fa in una tappa e a che punto siamo (tabella "Status" in fondo) | Quando vuoi sapere come sta andando |
| `ARCHITECTURE.md` | Come funziona tecnicamente | Solo se sei curioso (è in inglese e tecnico) |
| `docs/adr/` | Perché abbiamo preso ogni decisione | Solo se vuoi il "perché" di una scelta |

---

## 3. Le tappe

| Tappa | Cosa succede | Cosa fai tu | Tuo tempo |
|---|---|---|---|
| **M0** | Si prepara il PC, si crea il progetto su GitHub, si misura quanto è veloce un programma che esiste già (Apollo) | Installi i programmi (premi Run e "Sì"), controlli il tablet, fai la misura con la fotocamera | ~2 ore in tutto |
| **M1** | Nasce la prima versione vera di Vetro: tablet come monitor, in Wi-Fi e con il cavo, con touch e penna | Approvi il piano, provi l'app alla fine, misuri con la fotocamera | ~1 ora a fine tappa |
| **M2** | Colleghi il cavo e funziona da solo, senza toccare nulla sul tablet | Attacchi e stacchi il cavo quando te lo chiedono | ~30 min |
| **M3** | Se stacchi il cavo, Vetro passa al Wi-Fi senza interrompersi | Attacchi e stacchi il cavo | ~20 min |
| **v1.0 e oltre** | Rifiniture, store, italiano, Linux | Come sopra | — |

---

## 4. Una volta sola: prepara l'app Claude

1. **Sul PC** apri l'app **Claude**.
2. In alto scegli la scheda **Code**.
3. Scegli la cartella **`Progetto_senza_nome`** (è la cartella del progetto).
4. **Sul telefono** installa l'app **Claude** e accedi con lo stesso account: così ti arrivano le notifiche.

---

## 5. Come avviare una tappa (vale per tutte)

Esempio con la tappa M0. Per le altre cambia solo il nome (M1, M2…).

1. Nell'app Claude, scheda **Code**, cartella `Progetto_senza_nome`, apri una **nuova sessione**.
2. Nel selettore del modello scegli **Opus 5.5** e come effort **High**.
3. Come modalità dei permessi scegli **Auto**. (Così gli agenti lavorano senza chiederti il permesso per ogni comando normale. Le cose pericolose restano comunque bloccate: le trovi elencate in `.claude/settings.json`.)
4. Scrivi:

   ```
   /tappa M0
   ```

   e premi **Invio**.
5. Claude legge i documenti e ti scrive un **piano breve** (al massimo 15 righe, in italiano): cosa farà, in che ordine, cosa devi fare tu.
6. Leggilo. Se ti va bene, scrivi:

   ```
   ok
   ```

   Se qualcosa non ti torna, scrivilo con parole tue: Claude correggerà il piano.
7. Da qui in poi **puoi andare a studiare**. Claude lavora e ti scrive solo quando serve te (vedi punto 8).

---

## 6. Come riprendere una tappa

Capita in tre casi:
- la quota di Claude Pro è finita e poi si è ricaricata;
- hai chiuso l'app o spento il PC;
- ti arriva la notifica del **pilota automatico** (vedi punto 7).

Cosa fare:
1. Apri l'app Claude → **Code** → cartella `Progetto_senza_nome` → **nuova sessione**.
2. Modello **Opus 5.5**, effort **High**, permessi **Auto**.
3. Scrivi, per esempio:

   ```
   /tappa M1 riprendi
   ```

4. Claude rilegge lo stato da GitHub e riparte esattamente da dove era rimasto. Non si perde nulla, perché lo stato è salvato su GitHub e non nella chat.

---

## 7. Il pilota automatico

**Cosa fa:** tre volte al giorno (alle 9, alle 14 e alle 20) controlla tre cose: il PC è collegato a internet, è attaccato alla corrente, c'è lavoro pronto. Se tutte e tre sono vere, ti manda una notifica tipo:

> Vetro: posso riprendere la tappa M1? Prossimo lavoro: … Apri l'app Claude e scrivi /tappa M1 riprendi — oppure ignora.

**Cosa NON fa:** non comincia mai a lavorare da solo. Lavora solo se tu apri l'app e scrivi il comando del punto 6.

**Se il PC era spento:** quando riapri l'app, il pilota automatico ti chiede una volta sola (non ti riempie di notifiche).

**Se vuoi ignorarlo:** ignora la notifica. Non succede nulla.

**Se vuoi spegnerlo del tutto:** in una sessione Claude scrivi "disattiva le attività pianificate di Vetro".

Il pilota automatico viene creato all'inizio della tappa M1, e solo se dici di sì.

---

## 8. Le notifiche: cosa significano

| Notifica | Cosa vuol dire | Cosa fai |
|---|---|---|
| "posso riprendere la tappa…?" | C'è lavoro pronto | Se puoi, segui il punto 6. Altrimenti ignora |
| "serve una tua decisione" | Claude è bloccato su una scelta | Apri la sessione, leggi la domanda, rispondi (c'è sempre una risposta consigliata) |
| "servono le prove fisiche" | Bisogna attaccare un cavo, usare la penna o fare una foto | Apri la sessione: trovi l'elenco dei passi, numerati |
| "la tappa è pronta" | Il lavoro è finito e aspetta il tuo controllo | Segui il punto 10 |
| "il controllo delle prestazioni è fallito" | Una modifica ha reso Vetro più lento, anche nella seconda prova | Niente di urgente: Claude ci lavora alla prossima ripresa |

---

## 9. Il banco di prova notturno

Di notte (alle 2) Vetro può provarsi da solo sul tablet vero e misurare la sua velocità. Lo fa **solo se**:
1. il **tablet** è collegato al PC con il cavo e in carica;
2. il **PC** è attaccato alla corrente e acceso;
3. l'app **Claude** è aperta (anche ridotta a icona);
4. non stai usando il PC da almeno 10 minuti.

Lasciare il tablet collegato vuol dire "sì, puoi provare". Se non lo colleghi, la prova salta. Non cambia mai il codice: misura e basta.

**Per ora la prova di velocità va fatta con te presente**, perché l'app sul tablet non si ricollega ancora da sola: serve un tocco su **Pair**. Come si fa:

1. **Una volta sola**, in PowerShell nella cartella del progetto: `rustup target add aarch64-linux-android --toolchain stable-x86_64-pc-windows-msvc` (serve per compilare la parte del tablet). Non serve ricordarlo: se manca un pezzo di Rust, la prova si ferma con "PROBLEMA" e scrive il comando esatto da copiare. La prova usa sempre il Rust per Windows "MSVC", anche se il tuo Rust predefinito è un altro; da sola non installa mai niente. Se Claude te lo dice, anche `adb -s model:SM_X906B uninstall dev.vetro.app` (il nome del modello fa sì che il comando valga solo per il tablet, mai per il telefono; l'app sul tablet era firmata in un altro modo; cancella gli abbinamenti salvati nel tablet).
2. Collega il **tablet** con il cavo USB, schermo acceso e sbloccato, sullo stesso Wi-Fi del PC. Il **PC** in carica. Se il motore di Vetro è già acceso, chiudilo (Ctrl+C nella sua finestra): la prova ne avvia uno suo. Se hai installato Vetro con l'installer, chiudi **prima** l'icona vicino all'orologio (tasto destro, **Quit tray**) e **poi** `vetro-engine` da Gestione attività: se l'icona resta aperta, Vetro riaccende il motore da solo e la prova trova la porta occupata. Il telefono o altri dispositivi Android possono restare collegati: la prova usa solo il tablet (modello SM-X906B) e non tocca gli altri. Se il tablet non è collegato si ferma e te lo dice.
3. Avvia, per la prima prova: `powershell -NoProfile -ExecutionPolicy Bypass -File tools\hil\run-hil.ps1 -Transport wifi -Issue 14 -Pattern scripted -Seconds 120` (disegno "a fasi": 10 secondi di immagine in movimento e 10 secondi di schermo fermo, come un desktop su cui non succede niente, per 2 minuti). Quando Claude ti chiede di misurare la **base di confronto**, usa invece `powershell -NoProfile -ExecutionPolicy Bypass -File tools\hil\run-hil.ps1 -Transport wifi -Issue 14 -UpdateBaseline` (barre sempre in movimento: solo questa prova fa da base e da controllo). La base di confronto sono **5 prove di fila** da 2 minuti: il PC suona 5 volte e ogni volta tocchi **Pair** sul tablet. Se una prova non vale (per esempio il PC non era fermo), il comando la ripete da solo e suona ancora. Per ora la base si misura solo per il Wi-Fi: la prova via cavo si conta dopo la tappa del cavo USB (M1-14).
   Per la prova **via cavo** scrivi `-Transport usb` al posto di `-Transport wifi` e prima accendi sul tablet il **Tethering USB** (Impostazioni, cerca "Tethering USB"). Se il tethering è spento la prova si ferma subito e te lo dice, così una prova "via cavo" non passa mai di nascosto dal Wi-Fi. Se scrive che la rete del tethering è "Pubblica" e il firewall blocca il tablet, ti dà la riga già completa della regola del firewall da eseguire una volta in una PowerShell aperta come amministratore (è il punto 4 della sezione 14 quater). Per la prova **via Wi-Fi** il Tethering USB deve essere spento: se è acceso la prova si ferma e te lo dice.
4. **Da quel momento non toccare il PC** (né mouse né tastiera): la misura vale solo dopo 10 minuti di PC fermo. Il tablet puoi toccarlo.
5. Quando il PC fa **tre bip**, **sblocca il tablet** (lo schermo si accende da solo) e tocca **Pair**. Lascia il tablet sullo stream finché il comando non finisce (qualche minuto).
6. Il riassunto finisce da solo sulla issue della tappa. Se il comando scrive "PROBLEMA", copia a Claude la riga.

**Le righe nuove del riassunto, in parole semplici** (la prova "a fasi" non fa mai da controllo: il riassunto scrive "not gated"):
- **Feedback silence** ("silenzio del tablet"): il tablet manda al PC un resoconto ogni decimo di secondo. Se per più di mezzo secondo non arriva nulla, il PC abbassa la qualità per prudenza. Qui vedi quante volte è successo, per quanto tempo in tutto, e quante immagini complete (keyframe, le più pesanti) e quanti abbassamenti di qualità ci sono stati in quei momenti. Meno è, meglio è.
- **Scripted pattern** (solo con `-Pattern scripted`): i tempi di ogni passaggio divisi tra le fasi in movimento ("moving") e quelle ferme ("still"). Nelle fasi ferme il PC non manda immagini, quindi lì le righe sono quasi vuote: è giusto così.
- **Moving / Still**: quante immagini in tutto e al secondo, quante immagini complete e quanti cambi di qualità al minuto in ciascuna fase. Sullo schermo fermo i cambi di qualità sono sempre zero, perché non parte nessuna immagine: una decisione presa a schermo fermo si vede sulla prima immagine in movimento.
- **Still→moving transitions**: quante volte lo schermo è ripartito dopo una pausa, e quante volte il PC ha abbassato la qualità nel primo secondo dopo la ripartenza. Quegli abbassamenti possono essere falsi allarmi: Claude li controlla.

Se il PC non resta fermo abbastanza, la misura viene segnata **NOISY**: non è un errore, solo non conta per il controllo.

**Se il comando scrive "Prima prova fallita"**: una sola prova lenta può essere un caso (un piccolo blocco del Wi-Fi). Rilancia lo **stesso comando aggiungendo `-Confirm`** alla fine (un altro tocco su Pair). Solo se la seconda prova sbaglia nello stesso punto il controllo dice FALLITO; altrimenti scrive FLAKY (un caso) e la modifica va avanti. Se il comando scrive "Serve un'altra prova" (prova incompleta), rilancia lo stesso comando senza `-Confirm`; se si ripete, scrivilo a Claude. Se scrive "La base di confronto e' da rifare" (dopo un grande aggiornamento di Windows o di Android, o se il tablet e' passato a un'altra banda del Wi-Fi), scrivilo a Claude: ti dara' il comando per rifarla.

---

## 10. A fine tappa: il tuo controllo

Quando arriva la notifica "la tappa è pronta":

1. **Prove fisiche.** Apri `docs/manual-tests/<tappa>.md` (per M1: `docs/manual-tests/m1.md`; i problemi più comuni e come risolverli sono in `docs/troubleshooting.md`, in inglese). I passi segnati **[fisico]** sono tuoi: falli uno alla volta e scrivi accanto "ok" oppure cosa non va.
2. **Prove sullo schermo con Antigravity.** I passi segnati **[schermo]** li fa Antigravity (punto 12).
3. **Revisione con ChatGPT.** Segui il punto 11.
4. **Il tuo ok.** Nella sessione della tappa scrivi `ok, tappa approvata`. Oppure scrivi cosa non ti piace: Claude lo sistema prima di chiudere.

---

## 11. Revisione con ChatGPT (passo per passo)

1. Apri il file `docs/reviews/<tappa>-chatgpt.md` (lo prepara Claude a fine tappa).
2. Seleziona tutto (**Ctrl+A**) e copia (**Ctrl+C**).
3. Apri **ChatGPT** e incolla (**Ctrl+V**). Il file contiene già le istruzioni per ChatGPT: non devi scrivere altro. Invia.
4. Copia tutta la risposta di ChatGPT.
5. Torna nella sessione Claude della tappa e scrivi:

   ```
   Ecco la revisione di ChatGPT:
   ```

   poi incolla la risposta e invia. Claude la legge e decide cosa sistemare.

---

## 12. Antigravity (passo per passo)

1. Apri **Antigravity** e apri la cartella `Progetto_senza_nome`.
2. Crea un nuovo compito per l'agente e incolla questo testo (cambia `m1` con la tappa giusta):

   ```
   Esegui uno alla volta i passi marcati [schermo] nel file docs/manual-tests/m1.md.
   Per ogni passo scrivi "OK" oppure cosa è andato storto, con uno screenshot se possibile,
   nel file docs/manual-tests/results/m1-antigravity.md. Non modificare nessun altro file.
   ```

3. Quando Antigravity ha finito, scrivi nella sessione Claude della tappa: `Antigravity ha finito i test`.

---

## 13. Quando Claude ti chiede di installare qualcosa

Per sicurezza, gli agenti non possono installare programmi da soli. Ti mostrano il comando, e lo esegui tu:
1. Il comando appare in un riquadro con il pulsante **Run**. Premilo. (Oppure copialo in **PowerShell**.)
2. Se Windows chiede **"Consentire a questa app di apportare modifiche al dispositivo?"**, premi **Sì**.
3. Quando ha finito, scrivi nella sessione: `fatto`.

**La finestra del Firewall di Windows (dalla tappa M1, al più tardi quando nella M1-6 avvii tu `vetro-engine`):** la prima volta che il motore parte, Windows chiede se permettergli di usare la rete. **Prima**, controlla che il Wi-Fi di casa sia impostato come **Privata**: Windows di solito segna come *Pubblica* una rete appena collegata, e in quel caso il firewall blocca il tablet. Vai su Impostazioni → Rete e Internet → Wi-Fi → (la tua rete) → **Tipo di profilo di rete** e scegli **Privata**. **Poi**, nella finestra del firewall, spunta solo **Reti private** e togli la spunta da **Reti pubbliche**, poi premi **Consenti accesso**. Così il tablet raggiunge il PC a casa, ma non sulle reti di bar, treni o università. Con il cavo USB (Tethering USB) è diverso: Windows segna la rete del cavo come Pubblica a ogni accensione, quindi al posto di "Privata" serve una regola del firewall solo per il cavo, da creare una volta (sezione 14 quater); se manca, la prova di velocità si ferma e ti scrive la riga da eseguire in una PowerShell aperta come amministratore. Se hai sbagliato, scrivilo a Claude: ti dà il comando per sistemarlo. **Attenzione:** la finestra del firewall torna ogni volta che parte una versione di prova del motore da una cartella nuova (per esempio quando Claude misura una modifica prima di unirla). Rispondi sempre allo stesso modo: solo **Reti private**, poi **Consenti accesso**. Se la chiudi o premi Annulla, Windows blocca quella versione e il tablet non si collega: scrivilo a Claude.

**Scaricare FFmpeg (tappa M0-1):** Claude ti dà il comando `tools\fetch-ffmpeg.ps1` da incollare in PowerShell, dalla cartella del progetto. Scarica circa 15 MB da GitHub (la versione di FFmpeg che Vetro si costruisce da solo, solo con i codificatori che usa) e controlla che il file sia quello atteso: se non lo è, si ferma senza installare nulla. Se ti dice che la release non è ancora pubblicata, è il passo qui sotto. Alla fine ti dà un secondo comando, per impostare `FFMPEG_DIR`: incollalo, poi apri un nuovo terminale.

**Pubblicare FFmpeg (una volta per ogni nuova versione di FFmpeg, la prima dopo la PR della issue #67):** FFmpeg lo costruisce GitHub da solo, ma metterlo nella pagina delle release del progetto spetta a te, perché è una pubblicazione. Quando Claude te lo chiede, in PowerShell dalla cartella del progetto:
0. `git switch main` e poi `git pull` (porta la cartella del progetto all'ultima versione di `main`: il passo 3 controlla i file con i valori scritti nel progetto, e con una cartella vecchia darebbe un errore che non c'entra).
1. `$r = gh run list --repo FerdinandoConte/vetro --workflow ci.yml --branch main --event push --status success --limit 1 --json databaseId,headSha | ConvertFrom-Json; $run = $r.databaseId; $sha = $r.headSha; "$run $sha"` (trova l'ultimo controllo riuscito dopo un merge su `main`, non quello di una PR, e ne scrive due valori: il numero della prova e il codice della versione). Se non compaiono **due** valori, fermati e scrivilo a Claude.
2. `gh run download $run --repo FerdinandoConte/vetro --name vetro-ffmpeg --dir $env:TEMP\vetro-ffmpeg-8.1.4-1` (scarica in una cartella col nome della versione i sei file costruiti da GitHub: lo zip, i quattro archivi del codice sorgente e `SHA256SUMS`).
3. `powershell -NoProfile -ExecutionPolicy Bypass -File tools\fetch-ffmpeg.ps1 -From $env:TEMP\vetro-ffmpeg-8.1.4-1` (controlla sul tuo PC tutti e sei i file: lo zip e i quattro archivi del codice sorgente devono essere proprio quelli fissati nel progetto, e `SHA256SUMS` deve elencarli tutti; poi installa lo zip). Deve scrivere `Published FFmpeg files match the pins`. Se scrive un errore in rosso, fermati e scrivilo a Claude: quei file non vanno pubblicati.
4. `gh release create ffmpeg-8.1.4-1 --repo FerdinandoConte/vetro --target $sha --prerelease --title "FFmpeg 8.1.4 per Vetro (build 1)" --notes "FFmpeg LGPL costruito da tools/ffmpeg/build.sh (ADR-0020), con il codice sorgente di tutto ciò che contiene." $env:TEMP\vetro-ffmpeg-8.1.4-1\vetro-ffmpeg-8.1.4-1-win64.zip $env:TEMP\vetro-ffmpeg-8.1.4-1\ffmpeg-8.1.4.tar.xz $env:TEMP\vetro-ffmpeg-8.1.4-1\libvpl.tar.gz $env:TEMP\vetro-ffmpeg-8.1.4-1\nv-codec-headers.tar.gz $env:TEMP\vetro-ffmpeg-8.1.4-1\amf-headers.tar.gz $env:TEMP\vetro-ffmpeg-8.1.4-1\SHA256SUMS`

Il codice sorgente va nella stessa release del file: lo chiede la licenza di FFmpeg. Prima di questo passo non si può fare nessuna release di Vetro. Non cancellare mai una vecchia release `ffmpeg-*`: gli installer già distribuiti rimandano lì per il loro codice sorgente. Quando hai finito, scrivi `fatto`.

---

## 14. Preparare il tablet (una volta sola, tappa M0)

Servono solo sul **tuo** tablet, per lo sviluppo. Chi userà Vetro non dovrà farlo.

1. **Attiva le Opzioni sviluppatore:** Impostazioni → **Informazioni sul tablet** → **Informazioni software** → tocca **7 volte** "Numero build". Se chiede il PIN, inseriscilo.
2. **Attiva il debug:** Impostazioni → **Opzioni sviluppatore** → accendi **Debug USB** e **Debug wireless**.
3. **Collega il tablet al PC** con il cavo. Sul tablet compare "Consentire il debug USB?": spunta **Consenti sempre da questo computer** e premi **OK**.
4. **Controlla il tethering:** Impostazioni → **Connessioni** → **Hotspot mobile e tethering**. C'è la voce **Tethering USB**? Scrivi a Claude "sì, c'è" oppure "no, non c'è".
5. Scrivi a Claude la **versione di Android**: Impostazioni → Informazioni sul tablet → Informazioni software → "Versione Android".

---

## 14 bis. Provare l'app sul tablet (tappa M1-6)

Questo è il controllo fisico della tappa M1-6: collegare il tablet al motore. Serve il tablet con il debug USB attivo (sezione 14), il cavo USB per installare l'app e il Wi-Fi di casa, **lo stesso** per PC e tablet. Il PC deve avere il Wi-Fi impostato come **Privata** (sezione 13). Per `gpu-bars` serve anche FFmpeg, già scaricato (sezione 13, "Scaricare FFmpeg").

**Cosa aspettarti:** con `--test-pattern` il motore manda un disegno di prova, non il desktop (il desktop vero si vede con il driver installato e senza `--test-pattern`, sezione 14 ter). Con `--test-pattern gpu-bars` vedi **barre colorate che si muovono**. In alto a sinistra compare **Streaming** e il tablet resta a **120 Hz**. Se compare "Connection failed" o "No picture", scrivi a Claude cosa hai visto.

1. **Scarica l'app.** Apri PowerShell nella cartella del progetto (`cd $HOME\Progetto_senza_nome`) e restaci per i punti 1 e 3. Claude ti dice il numero della prova automatica, qui `NUMERO`. Solo l'APK va in una cartella temporanea, fuori dal progetto:
   `gh run download NUMERO --name vetro-debug-apk --dir $env:TEMP\vetro-apk`
2. **Installa sul tablet** (cavo USB collegato, ti chiede di consentire il debug: Consenti):
   `adb -s model:SM_X906B install -r $env:TEMP\vetro-apk\app-debug.apk`
   Se compare `INSTALL_FAILED_UPDATE_INCOMPATIBLE`, sul tablet c'è già una versione firmata in un altro modo: scrivi `adb -s model:SM_X906B uninstall dev.vetro.app` e rifai l'installazione. Attenzione: questo cancella anche gli abbinamenti salvati nell'app, quindi dovrai abbinare di nuovo.
3. **Avvia il motore** (sempre da PowerShell nella cartella del progetto). La prima volta Windows mostra la finestra del firewall: spunta solo **Reti private** (sezione 13).
   `cargo run -p vetro-engine --release -- --no-vdd --pair --test-pattern gpu-bars`
   **Avvia il motore sempre dallo stesso posto.** L'app Claude per desktop tiene una sua copia privata di `%LOCALAPPDATA%`: un motore avviato da Claude e uno avviato da te nel tuo terminale possono quindi avere identità o abbinamenti diversi, perché ciò che si salva da una parte può non essere visto dall'altra: il tablet li vede come due PC diversi (il secondo richiede un nuovo abbinamento). Per le prove di abbinamento scegli un posto solo, di solito il tuo PowerShell, e usa sempre quello.
   Il motore sceglie da solo l'indirizzo del PC sul Wi-Fi. Se invece dice che non ne trova uno, scrivi `ipconfig`, cerca sotto "Scheda Wi-Fi" la riga **Indirizzo IPv4** (per esempio `192.168.1.20`) e aggiungi `--bind 192.168.1.20:47800` al comando.
   Rete alternativa: va bene anche l'hotspot con password del tuo telefono (sul PC impostalo su **Privata**). Ma la ricerca automatica potrebbe non funzionare lì, e le misure di velocità vanno fatte sul Wi-Fi di casa.
4. **Il motore stampa una riga** che inizia con `vetro://pair?...`: è il codice di abbinamento. Vale **5 minuti** e **una volta sola**. Non incollarlo in chat, nelle issue, in un sito o in un messaggio a nessuno. Lascia il motore acceso.
5. **Passa il codice al tablet.** Il motore stampa un testo; il disegno QR lo fa la finestra **Vetro** (M1-12). Tre modi:
   - **Con la finestra Vetro (più semplice):** con il motore acceso (anche senza `--pair`), apri una **seconda finestra PowerShell** nella cartella del progetto e scrivi `powershell -NoProfile -ExecutionPolicy Bypass -File tools\run-tray.ps1`. La prima volta compila per diversi minuti (il PC può rallentare: lascialo lavorare); le volte dopo è veloce. Lo script compila e avvia Vetro: non installa nulla e non chiede i permessi di amministratore. Si apre la finestra Vetro e compare un'icona rotonda vicino all'orologio (grigia = motore spento, blu = pronto, verde = in streaming). Premi la scheda **Pair**, poi **Show pairing code**, e inquadra il QR con la camera del tablet (la prima volta Android chiede il permesso **Fotocamera**). Il QR sparisce da solo dopo 5 minuti, appena lo usi, o quando premi **Hide code** o chiudi la finestra. Le schede **Devices** (elenco tablet, con **Unpair**) e **Settings** (velocità massima) sono nella stessa finestra. Chiudere la finestra non ferma il motore; **Quit tray** (menu dell'icona, tasto destro) chiude solo la finestra Vetro.
   - **Con il cavo (più comodo):** apri una **seconda finestra PowerShell** (il motore resta acceso nella prima), copia la riga del motore e scrivi il comando qui sotto, incollando la riga dove c'è `RIGA`. Tieni le virgolette come sono (doppie fuori, singole dentro).
     `adb -s model:SM_X906B shell am start -a android.intent.action.VIEW -d "'RIGA'"`
     Sul tablet si apre Vetro con il codice già nel campo.
   - **A mano:** apri Vetro sul tablet, premi **Pair a new PC** e scrivi la riga nel campo.
   Se hai un QR di quella riga (anche non fatto dalla finestra Vetro), basta inquadrarlo con la camera (la prima volta Android chiede il permesso **Fotocamera**). Il QR va fatto solo con un programma che funziona senza internet, **mai** con un sito: il codice è un segreto.
   Prima di premere Pair tieni il tablet in orizzontale; se Vetro si apre in una finestra (modalità desktop di Samsung), ingrandiscila a schermo intero.
6. **Sul tablet premi Pair.** Sullo schermo intero compare "Connecting...", poi **Streaming**, e sotto `panel 120 Hz, vsync 120/s`. Nel terminale del motore compare `session with ... (newly paired)`.
7. **Scrivi a Claude cosa hai visto**: le due righe del tablet (testo e Hz) e se il PC ha scritto `newly paired`. Se compare **Not paired**, il codice era scaduto o già usato: riavvia il motore (punto 3) e riprova dal punto 4. Se compare **Connection lost: reconnecting...**, il tablet non sente più il PC (Wi-Fi spento, PC in sospensione o motore chiuso di colpo): riprova da solo e l'immagine torna quando torna la rete; per smettere, torna indietro. Dopo 5 minuti senza immagine Vetro non tiene più acceso lo schermo, che si spegne da solo come al solito: se il PC è spento non consuma la batteria. Riaccendendo il tablet parte un nuovo collegamento; se il PC è ancora irraggiungibile, il tablet continua a riprovare da solo come sopra, e per smettere torni indietro. **Connection failed** compare invece se il primo collegamento non riesce o se il motore viene chiuso: controlla che il PC sia acceso, con il motore avviato e sullo stesso Wi-Fi, poi torna indietro e riconnetti. Se compare **PC error: reconnecting...**, il PC ha avuto un problema con il video e il tablet si sta ricollegando da solo: aspetta qualche secondo. Se compare **PC error** senza "reconnecting", il PC non riesce a far partire o a continuare il video nemmeno dopo vari tentativi: guarda il motivo nella finestra **Vetro** sul PC (scheda **Status**), poi torna indietro e riconnetti; se succede di nuovo, dillo a Claude. Se compare **The PC is not ready for this tablet**, sul PC manca lo schermo virtuale (il driver è assente o spento) oppure non ha la risoluzione del tablet: riprovare non serve e il tablet non riprova da solo. Guarda il motivo nella finestra **Vetro** sul PC (scheda **Status**) e dillo a Claude: di solito serve un passo da amministratore, che ti prepara lui. Per uscire dallo schermo intero fai il gesto "indietro" **due volte di seguito**: la prima volta compare **Go back again to leave** ("torna indietro di nuovo per uscire"), così un tratto partito dal bordo non chiude lo stream per sbaglio. Quando il tablet non è in streaming (si sta collegando, sta riprovando o c'è un errore) basta una volta. Tre dita insieme sullo schermo mostrano o nascondono la scritta.
8. **Controlla l'elenco dei PC (ricerca automatica):** apri la schermata iniziale di Vetro con il motore acceso. Entro 8 secondi sotto **PCs on this Wi-Fi** deve comparire il tuo PC e, se è già abbinato, **Connect** deve avviare lo stream. Poi imposta la rete del PC su **Pubblica** (sezione 13) e riapri l'app: non deve trovare nulla e compare l'avviso **No PC found**. Rimetti la rete su **Privata** quando hai finito. Scrivi a Claude cosa hai visto.

Il motore ora **si ricorda i tablet abbinati** anche dopo un riavvio: li tiene nel file `paired.json`, nella cartella `%LOCALAPPDATA%\Vetro` (accanto a `identity.bin`). Quindi abbini un tablet una volta sola. Nella schermata iniziale dell'app c'è ora l'elenco **PCs on this Wi-Fi**: mostra i PC trovati in automatico sul Wi-Fi; per quelli già abbinati compare **Connect**, per gli altri serve ancora il codice (**Pair a new PC**). Se dopo qualche secondo non trova nulla, l'app scrive **No PC found**: controlla che tablet e PC siano sullo stesso Wi-Fi e che sul PC la rete sia **Privata**.

Due casi in cui il motore **si rifiuta di partire** e scrive perché:
- **"is another vetro-engine running?"**: c'è già un motore acceso (magari in un'altra finestra PowerShell). Chiudi quella finestra, oppure premi **Ctrl+C** dentro, poi riprova.
- **Un messaggio che nomina `paired.json`**: il file dei tablet abbinati è rovinato. Il motore non lo tocca, per non perdere i tuoi abbinamenti. Scrivi a Claude il messaggio esatto. Se vuoi ripartire subito, cancella quel file: il motore riparte, ma **dimentica tutti i tablet** e dovrai abbinarli di nuovo.

---

## 14 ter. Provare l'installer di Windows (tappa M1-15, versione non firmata)

L'installer mette sul PC i programmi Vetro (la finestra **Vetro** e il motore) con un doppio clic, senza compilare niente. Per ora è **non firmato**: non ha ancora la firma digitale (arriva con SignPath, vedi la issue #29), quindi Windows ti avvisa. Il lavoro vero (collegare il tablet) resta quello della sezione 14 bis.

1. **Scarica l'installer.** Come per l'app del tablet: apri PowerShell nella cartella del progetto e scrivi (Claude ti dice il numero della prova automatica, qui `NUMERO`):
   `gh run download NUMERO --name vetro-unsigned-installer --dir $env:TEMP\vetro-installer`
   Il file si chiama `Vetro_0.0.0_x64-setup.exe` (circa 35 MB). Il file sta fuori dal progetto, in una cartella temporanea.
2. **Avvialo** con doppio clic. Windows mostra **"Windows ha protetto il PC"** (SmartScreen): è normale perché non è firmato. Premi **Ulteriori informazioni**, poi **Esegui comunque**. Fallo solo per un file che hai scaricato tu col comando qui sopra.
3. **Non chiede i permessi di amministratore**: si installa solo per il tuo utente, nella cartella `%LOCALAPPDATA%\Vetro`. Se manca WebView2 (su Windows 11 c'è già) lo scarica da solo.
4. **Si avvia da solo** quando accedi a Windows: parte la finestra **Vetro** (icona vicino all'orologio) e questa avvia il motore in silenzio. Se il motore si blocca o si chiude male, Vetro lo riaccende da solo dopo pochi secondi. Se non resta acceso dopo 5 tentativi (circa un minuto) smette, e nella scheda **Status** scrive il motivo e cosa fare: sistema il problema, poi chiudi Vetro dall'icona (tasto destro, **Quit tray**) e riaprilo dal menu Start. Per non farlo partire: Impostazioni, App, **Avvio**, spegni **Vetro**.
5. **Lo schermo virtuale NON viene installato.** I file del driver (VDD) sono nella cartella `%LOCALAPPDATA%\Vetro\vdd`, ma installare un driver richiede i permessi di amministratore, quindi è un passo a parte: lo fai tu, una volta sola, con lo script `tools\vdd-admin.ps1`, e **solo quando Claude te lo chiede**.
   - **Guardare senza cambiare niente** (PowerShell normale, nella cartella del progetto): `powershell -NoProfile -ExecutionPolicy Bypass -File tools\vdd-admin.ps1`. Scrive cosa c'è già e cosa farebbe.
   - **Farlo davvero** (PowerShell aperto **come amministratore**, nella cartella del progetto): lo stesso comando con ` -Apply` in fondo. Installa il driver se manca, aggiunge le risoluzioni del tablet e impedisce ai programmi normali di modificare le impostazioni del driver. Scrive ogni modifica che fa; lo schermo può lampeggiare.
   - **Tornare indietro:** lo stesso comando con ` -Undo` rimette la cartella del driver com'era prima. Con ` -RemoveDriver` toglie il driver.

   Senza driver il motore installato non parte (serve `--no-vdd`, sezione 14 bis): l'icona resta grigia e la scheda **Status** scrive che manca il "Virtual Display Driver". Con il driver, quando il tablet si collega compare un secondo schermo a destra del tuo: lo schermo può lampeggiare un attimo. Sparisce 10 secondi dopo che il tablet si scollega, e il tuo schermo torna alla risoluzione di prima. Quando il motore **si avvia**, toglie lo schermo virtuale solo se lo aveva acceso Vetro e poi il motore si era chiuso male (per esempio un blocco del PC). Se invece lo schermo virtuale l'avevi acceso tu (con Win+P o dalle Impostazioni), il motore non lo spegne: dopo l'uso con il tablet lo rimette com'era. Se il tablet scrive **PC error**, apri la finestra **Vetro** sul PC: nella scheda **Status** c'è il motivo. Se le finestre restano in un posto strano, apri Impostazioni, Sistema, **Schermo**, seleziona lo schermo virtuale e scegli di disconnetterlo (non usare **Win+P**, **Solo schermo PC**, se hai un monitor esterno: spegne anche quello). Dalla tappa M1-9 sul tablet vedi il secondo schermo vero, con la freccia del mouse. La schermata di blocco (Win+L) si vede normalmente sul tablet. Quando invece compare la richiesta del PIN o della password, oppure una finestra "Vuoi consentire..." di Windows, il tablet resta fermo sull'ultima immagine e in basso compare una scritta: è normale, Windows non lascia copiare quelle schermate. Quando le chiudi, l'immagine riparte da sola.
6. **Per toglierlo:** Impostazioni, App, App installate, **Vetro**, Disinstalla. Toglie anche l'avvio automatico. Non toglie il driver dello schermo virtuale (passo a parte). Se dopo la disinstallazione resta acceso uno schermo in più, apri Impostazioni, Sistema, **Schermo**, seleziona lo schermo virtuale e scegli di disconnetterlo (non usare **Win+P**, **Solo schermo PC**, se hai un monitor esterno: spegne anche quello). La disinstallazione chiede se cancellare anche i dati dell'app: se spunti la casella, vanno via anche la chiave privata del PC e l'elenco dei tablet abbinati (dovrai abbinare di nuovo); se non la spunti restano.

---

## 14 quater. Il cavo USB (Tethering USB, tappa M1-14)

Con il cavo il tablet si collega al PC come una piccola rete via USB: il **Tethering USB**. Il tablet non può accenderlo da solo (Android non lo permette alle app), quindi lo accendi tu ogni volta che colleghi il cavo: Impostazioni, cerca "Tethering USB". Quando è acceso, Vetro **preferisce il cavo**: il codice di abbinamento (QR) elenca per primo l'indirizzo del cavo e il tablet usa quello; se il cavo non c'è, usa il Wi-Fi come prima.

**Una volta sola, con il Tethering USB acceso** (serve l'amministratore, quindi lo fai tu):
1. Collega il tablet con il cavo e accendi il **Tethering USB**. Aspetta una decina di secondi.
2. Apri PowerShell **come amministratore** (tasto Start, scrivi `PowerShell`, tasto destro, **Esegui come amministratore**; a "Consentire a questa app di apportare modifiche?" premi **Sì**) e incolla questa riga:
   `Get-NetAdapter | Where-Object InterfaceDescription -Match 'Remote NDIS|RNDIS|UsbNcm' | ForEach-Object { Set-NetIPInterface -InterfaceIndex $_.ifIndex -InterfaceMetric 500 -ErrorAction Stop; "Fatto: $($_.Name), numero $($_.ifIndex)" }`
3. Deve comparire una riga come `Fatto: Ethernet 3, numero 21` (il nome e il numero cambiano da PC a PC). Segnati il **nome** (qui `Ethernet 3`, serve al punto 4) e il **numero** (serve solo se un giorno vuoi annullare).
   - **Non compare niente:** la riga non ha trovato il cavo, cioè il Tethering USB è spento o non è ancora pronto. Accendilo, aspetta dieci secondi e rifai il punto 2.
   - **Compare una scritta rossa e niente `Fatto`:** aspetta mezzo minuto e rifai il punto 2. Se succede ancora, copia la scritta rossa a Claude.
4. Nella stessa finestra incolla la riga della regola del firewall, mettendo al posto di `NOME` il nome del punto 3 e al posto di `CARTELLA` la cartella del progetto (quella dove c'è il file `CLAUDE.md`):
   `New-NetFirewallRule -DisplayName 'Vetro (cavo USB)' -Direction Inbound -Action Allow -Protocol UDP -Program 'CARTELLA\target\release\vetro-engine.exe' -Profile Public -InterfaceAlias 'NOME' -RemoteAddress LocalSubnet`
   **Più semplice:** lancia una prova via cavo (sezione 9, `-Transport usb`): se la regola manca si ferma e ti scrive questa riga già completa, con il nome e la cartella giusti. Copiala da lì. Poi chiudi la finestra.

**Cosa fa, in parole semplici:**
- **Il firewall lascia passare il cavo:** ogni volta che accendi il Tethering USB, Windows vede la rete del cavo come una rete **nuova** e la segna *Pubblica* (per questo "Privata" non restava), e il permesso di Vetro nel firewall vale solo per le reti private (sezione 13). La regola del punto 4 lascia passare **solo** il motore di Vetro, **solo** dal cavo (la scheda `NOME`), **solo** dagli indirizzi del tablet e **solo** il traffico UDP che Vetro usa. Il Wi-Fi del bar o dell'università resta bloccato come prima. Perché è sicuro: [ADR-0023](../adr/0023-tethering-firewall-rule.md).
- **Internet resta sul Wi-Fi:** senza questo passo Windows può decidere di andare su Internet **attraverso il tablet**, passando dal cavo (il PC "ruba" la connessione del tablet). Il video ne soffre e, se il tablet usa i dati del telefono, li consuma. La riga dice a Windows di usare il cavo solo per Vetro e il Wi-Fi per Internet.

Windows si ricorda tutte e due le cose anche alle accensioni successive del tethering. Se il motore scrive `carries this PC's default route`, rifai il punto 2. Se una prova via cavo ti dice di nuovo che il firewall blocca il tablet (succede se cambi tablet o se Windows crea una scheda nuova per il cavo), incolla la riga che ti scrive. Se invece ti dice di lanciare la prova **solo dalla cartella principale del progetto**, non incollare niente: la prova è partita da una copia di lavoro di Claude (`.claude\worktrees`), che non ha mai una regola; rilanciala dalla cartella principale (o scrivilo a Claude).

**Per annullare** (di solito non serve): in PowerShell come amministratore, con il Tethering USB acceso, scrivi questa riga mettendo al posto di `N` il numero che hai segnato al punto 3 (se non l'hai segnato, rifai la riga del punto 2: lo riscrive):
`Set-NetIPInterface -InterfaceIndex N -AutomaticMetric Enabled`
Così Windows torna a decidere da solo quale rete usare per Internet. Per togliere la regola del firewall (tutte quelle con questo nome, anche le copie per altre cartelle):
`Remove-NetFirewallRule -DisplayName 'Vetro (cavo USB)'`
Poi però Vetro non passa più dal cavo.

Per una prova **via Wi-Fi** spegni il Tethering USB: altrimenti il tablet userebbe il cavo. La prova di velocità con `-Transport wifi` si ferma e te lo dice.

---

## 14 quinquies. Firmare Vetro: SignPath (Windows) e chiave dell'APK (tappa M1-15, issue #29)

SignPath Foundation firma gratis l'installer dei progetti open source, così Windows smette di avvisare. La risposta richiede giorni. **Può anche essere un no:** le loro condizioni (https://signpath.org/terms, lette il 2026-12-23) chiedono un programma **già pubblicato** e una certa **notorietà** che un progetto nuovo non ha.

**Prima di fare domanda**
1. Su GitHub: foto del profilo, **Settings**, **Password and authentication**: l'**autenticazione a due fattori** deve essere attiva. Conserva i codici di recupero.
2. Serve una prima versione non firmata pubblicata (SignPath firma solo programmi già distribuiti). È una pubblicazione, quindi la decidi tu: prima Claude scrive il numero di versione (`0.1.0-pre1`) in `Cargo.toml`, con una PR; quando dice che è pronta, in PowerShell: `gh workflow run release.yml --repo FerdinandoConte/vetro --ref main -f tag=v0.1.0-pre1`. Controlla nella pagina **Actions** che diventi verde e che in **Releases** compaia `v0.1.0-pre1` (questo comando non è mai stato provato: se fallisce, scrivilo a Claude).

**La domanda** (https://signpath.org/apply). Il modulo lo compili e lo invii solo tu. Se compare l'avviso dei cookie, puoi premere **Refuse**.

| Campo | Cosa mettere |
|---|---|
| Project Name | `Vetro` |
| Repository URL | `https://github.com/FerdinandoConte/vetro` |
| Homepage URL | `https://github.com/FerdinandoConte/vetro` |
| Download URL | lascia vuoto (vuole una pagina che dica già che si usa SignPath) |
| Privacy Policy URL | `https://github.com/FerdinandoConte/vetro#privacy` |
| Wikipedia URL | vuoto |
| Tagline | `Use an Android tablet as a real extended monitor for a Windows PC, with touch and pen.` |
| Category | `Productivity` |
| Description | `Vetro adds a virtual monitor to Windows and streams it to an Android tablet over the local Wi-Fi network or USB tethering, at the tablet's native resolution and refresh rate, and sends touch and pen input back to the PC. Pairing is by QR code and the connection is mutually authenticated and encrypted. Written in Rust, with a Kotlin Android app.` |
| Reputation | `A new project, public since November 2026 and still pre-release: no media coverage or meaningful download numbers yet. What can be checked: the public history of pull requests with required CI on Windows, Linux and Android, automated tests, written architecture decisions and published latency measurements (https://github.com/FerdinandoConte/vetro/issues/14).` Se nel frattempo ci sono stelle, download o articoli, aggiungili: solo cose vere. |
| Maintainer Type | `Individual maintainer(s)` |
| Build System | `GitHub Actions` |
| First Name, Last Name, Email | i tuoi: stanno **solo** nel modulo di SignPath, mai nel progetto |
| Company Name | vuoto |
| Primary Discovery Channel | la voce che è vera per te |

Spunta le due caselle obbligatorie (hai letto il Code of Conduct; SignPath può conservare i tuoi dati). Quella sulle altre comunicazioni puoi lasciarla vuota. Poi **Submit**.

**Cosa aspettarsi:** una mail dopo qualche giorno. Possono chiedere altre informazioni (riporta la domanda a Claude, senza dati personali), accettare o rifiutare senza possibilità di ricorso. Se accettano:
1. Nel sito di SignPath attiva la verifica in due passaggi, poi crea il progetto `vetro`, le due politiche di firma e la configurazione dell'artefatto (fallo insieme a Claude). Le politiche sono: `test-signing`, con un certificato **di prova** di cui Windows non si fida (serve solo a controllare che la firma automatica funzioni: l'avviso di Windows **resta**); `release-signing`, con il certificato vero di SignPath Foundation, per le versioni che pubblichi (ogni firma la approvi tu).
2. Installa l'app GitHub **SignPath** sul repository.
3. Su GitHub: **Settings**, **Secrets and variables**, **Actions**: il segreto `SIGNPATH_API_TOKEN` e le variabili `SIGNPATH_ORGANIZATION_ID`, `SIGNPATH_PROJECT_SLUG` (`vetro`), `SIGNPATH_SIGNING_POLICY_SLUG` (`test-signing` per la prima prova; quando funziona, cambiala in `release-signing` **prima di pubblicare una versione**). Il token non va incollato in chat né in file.
4. Scrivi a Claude `fatto SignPath`.

**La chiave dell'APK (Android).** Non dipende da SignPath: puoi farla subito. L'app va firmata sempre con la stessa chiave: se la perdi, chi ha già l'app deve disinstallarla per aggiornarla.
1. In PowerShell, **fuori dalla cartella del progetto**:
   `mkdir $HOME\vetro-keys`
   `keytool -genkeypair -v -keystore $HOME\vetro-keys\vetro-release.jks -alias vetro -keyalg RSA -keysize 4096 -validity 10000 -dname "CN=Vetro contributors"`
   Se `keytool` non esiste, scrivilo a Claude (di solito è dentro Android Studio, cartella `jbr\bin`). Ti chiede una password: lunga, e salvata nel tuo gestore di password.
2. Fai una **seconda copia** di `vetro-release.jks` (chiavetta o tuo cloud personale). La chiave e la password **non vanno mai** nel progetto, in chat, nelle issue o nei log.
3. Dalla cartella del progetto, un comando alla volta (i tre senza `|` ti chiedono il valore):
   `[Convert]::ToBase64String([IO.File]::ReadAllBytes("$HOME\vetro-keys\vetro-release.jks")) | gh secret set ANDROID_KEYSTORE_BASE64`
   `gh secret set ANDROID_KEYSTORE_PASSWORD`
   `gh secret set ANDROID_KEY_ALIAS` (scrivi `vetro`)
   `gh secret set ANDROID_KEY_PASSWORD` (la stessa password di `ANDROID_KEYSTORE_PASSWORD`)
4. Scrivi a Claude `fatto APK`.

---

## 15. Come fermare tutto

- **Fermare il lavoro adesso:** nella sessione premi il pulsante **Stop**.
- **Fermare tutto finché non riapri:** chiudi l'app Claude. Anche il pilota automatico e le prove notturne si fermano.
- **Spegnere il pilota automatico per sempre:** scrivi in una sessione "disattiva le attività pianificate di Vetro".

---

## 16. Se qualcosa va storto

| Problema | Cosa fare |
|---|---|
| Claude dice che la quota è finita | Normale con il piano Pro. Aspetta la notifica del pilota automatico, poi segui il punto 6 |
| Non ricordo a che punto siamo | Apri `docs/milestones/<tappa>.md`, guarda la tabella "Status" in fondo |
| Il PC è lento mentre studio | Scrivi nella sessione: "rallenta, sto usando il PC". Gli agenti useranno meno risorse |
| Una notifica non è chiara | Apri la sessione e chiedi: "spiegami in parole semplici cosa ti serve" |
| Ho chiuso la sessione per sbaglio | Nessun problema: punto 6 |

---

## 17. Parole difficili

| Parola | Significato semplice |
|---|---|
| **Tappa (milestone)** | Un pezzo di progetto con un traguardo chiaro |
| **Agente** | Una copia di Claude che fa un lavoro preciso |
| **Sessione** | Una conversazione con Claude nell'app |
| **PR (pull request)** | Una proposta di modifica al codice, che va controllata prima di entrare |
| **CI** | I controlli automatici che GitHub fa su ogni modifica |
| **Latenza** | Il ritardo tra quando qualcosa cambia sul PC e quando lo vedi sul tablet |
| **HIL** | La prova automatica con il tablet vero collegato |
| **Quota** | Quanto puoi usare Claude prima di dover aspettare |
| **UAC** | La finestra di Windows che chiede "Consentire modifiche?" |
