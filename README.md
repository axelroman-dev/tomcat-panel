# Tomcat Panel

Panel web para administrar los Tomcat instalados en un mismo servidor, Linux o Windows. Es un solo ejecutable de unos 12 MB: la interfaz va incluida y no necesita base de datos ni internet.

- **Instancias:** registra los Tomcat que ya tienes o crea instancias nuevas desde Tomcat 9, 10.1 y 11, con puertos libres. Inicia, detiene y reinicia, y cambia una instancia de versión conservando su configuración.
- **Apps:** despliega un WAR sin reiniciar Tomcat, con respaldo y vuelta atrás automática si no arranca. Recarga, detiene o quita una sola app y mira sus sesiones.
- **Consola:** los logs en vivo, cada excepción con su traza, solo errores, saltar al siguiente error y pausa.
- **Configuración:** edita `conf/` con validación, diferencias y respaldo, y con formularios para puertos, memoria, usuarios de Tomcat y variables de entorno con secretos cifrados.
- **Monitoreo:** gráficas de CPU, memoria y sesiones, alertas por correo o webhook (Slack, Teams) y reinicio automático si un Tomcat se cae.
- **Equipo y CI/CD:** usuarios con roles, historial de cada acción, HTTPS propio y un token para desplegar desde GitHub Actions o Jenkins.

> **Estado:** versión 0.2, en beta. Está probado en Linux con Tomcat 9, 10.1 y 11 reales. En Windows se probó en un Windows Server real con Tomcat real, y el control de un Tomcat instalado como servicio del sistema todavía no se probó en un servidor real. Úsalo primero en un servidor de pruebas.

Es de uso libre, también en empresas, pero no se puede vender: mira [Licencia](#licencia).

![Inicio: las instancias con su estado y la actividad reciente](docs/inicio.png)

![Consola: una excepción con su traza, solo errores y saltar al siguiente](docs/consola.png)

![Desplegar un WAR: el panel dice antes si Tomcat se reinicia o solo se recarga la app](docs/desplegar.png)

## Índice

- [Instalar](#instalar)
- [Compilar](#compilar)
    - [Ejecutables para Linux y Windows desde Linux](#ejecutables-para-linux-y-windows-desde-linux)
    - [Desde Windows](#desde-windows)
    - [Publicar una versión](#publicar-una-versión)
- [Usar](#usar)
- [Crear instancias desde el panel](#crear-instancias-desde-el-panel)
    - [Java descargada por el panel](#java-descargada-por-el-panel)
    - [Cambiar la versión de Tomcat de una instancia](#cambiar-la-versión-de-tomcat-de-una-instancia)
- [Acceso al Manager en una instancia existente](#acceso-al-manager-en-una-instancia-existente)
- [Usuarios de Tomcat](#usuarios-de-tomcat)
    - [Claves con hash](#claves-con-hash)
- [Ajustes de una instancia](#ajustes-de-una-instancia)
- [Variables de entorno y secretos](#variables-de-entorno-y-secretos)
    - [Secretos cifrados](#secretos-cifrados)
- [Archivos de configuración](#archivos-de-configuración)
    - [Comprobar la configuración](#comprobar-la-configuración)
    - [Archivos de tus apps en conf/](#archivos-de-tus-apps-en-conf)
- [Varias instancias](#varias-instancias)
- [Usuarios del panel](#usuarios-del-panel)
- [Historial del panel](#historial-del-panel)
- [Recuperación automática](#recuperación-automática)
- [Alertas](#alertas)
    - [Correo](#correo)
    - [Webhook: Slack, Teams u otro sistema](#webhook-slack-teams-u-otro-sistema)
    - [Qué avisa](#qué-avisa)
- [Métricas](#métricas)
    - [Recursos: todas las instancias juntas](#recursos-todas-las-instancias-juntas)
- [Consola](#consola)
    - [Limpiar logs, work y temp](#limpiar-logs-work-y-temp)
- [Cómo despliega un WAR](#cómo-despliega-un-war)
- [Desplegar desde CI/CD con un token](#desplegar-desde-cicd-con-un-token)
    - [En varias instancias a la vez](#en-varias-instancias-a-la-vez)
- [Desplegar en varias instancias desde el panel](#desplegar-en-varias-instancias-desde-el-panel)
- [Reiniciar, detener y quitar una app](#reiniciar-detener-y-quitar-una-app)
- [Historial de despliegues](#historial-de-despliegues)
    - [Respaldos de las apps](#respaldos-de-las-apps)
- [Exportar e importar la configuración](#exportar-e-importar-la-configuración)
- [Puerto de apagado desactivado](#puerto-de-apagado-desactivado)
- [Sesiones de las apps](#sesiones-de-las-apps)
- [Acceso desde otro equipo](#acceso-desde-otro-equipo)
    - [HTTPS propio](#https-propio)
- [Dejarlo como servicio](#dejarlo-como-servicio)
    - [Linux (systemd)](#linux-systemd)
    - [Windows](#windows)
    - [Windows con NSSM](#windows-con-nssm)
- [Tomcat que ya corre como servicio](#tomcat-que-ya-corre-como-servicio)
- [Archivos del código](#archivos-del-código)
- [Licencia](#licencia)

## Instalar

Descarga el ejecutable de la última versión en [Releases](https://github.com/axelroman-dev/tomcat-panel/releases):

| Archivo | Para |
|---|---|
| `tomcat-panel-VERSIÓN-linux-x86_64-musl` | Servidores Linux. Es estático: corre en cualquier distribución de 64 bits, también las antiguas. El recomendado |
| `tomcat-panel-VERSIÓN-linux-x86_64` | Linux con una glibc reciente |
| `tomcat-panel-VERSIÓN-windows-x86_64.exe` | Windows de 64 bits. No pide instalar nada más |
| `SHA256SUMS.txt` | Las sumas SHA-256, para comprobar que la descarga llegó entera |

En Linux:

```
curl -LO https://github.com/axelroman-dev/tomcat-panel/releases/download/v0.2.3/tomcat-panel-0.2.3-linux-x86_64-musl
sha256sum -c --ignore-missing SHA256SUMS.txt   # opcional, con SHA256SUMS.txt descargado al lado
chmod +x tomcat-panel-0.2.3-linux-x86_64-musl
sudo mv tomcat-panel-0.2.3-linux-x86_64-musl /usr/local/bin/tomcat-panel
tomcat-panel --data /opt/tomcat-panel
```

En Windows, copia el `.exe` a una carpeta, por ejemplo `C:\tomcat-panel`, y ejecútalo desde una terminal en esa carpeta. El ejecutable no tiene firma digital, así que la primera vez Windows puede mostrar «Windows protegió su PC»: elige *Más información → Ejecutar de todas formas*. Si quieres comprobar que es el original, compara su SHA-256 (`Get-FileHash .\tomcat-panel-0.2.3-windows-x86_64.exe`) con el de `SHA256SUMS.txt`. Si lo descargaste con el navegador, también puedes quitarle la marca de descarga con `Unblock-File` en PowerShell.

La primera vez muestra en la terminal la contraseña del usuario `admin`. Abre http://127.0.0.1:9090 en el mismo servidor, o por un túnel SSH desde tu equipo (ver [Acceso desde otro equipo](#acceso-desde-otro-equipo)). Ejecútalo con el mismo usuario que ejecuta Tomcat, y para que arranque con el equipo, mira [Dejarlo como servicio](#dejarlo-como-servicio).

## Compilar

Para compilarlo tú mismo necesitas [Rust](https://rustup.rs). En Windows, el instalador también pide las Build Tools de Visual Studio.

```
cargo build --release
```

El resultado queda en `target/release/tomcat-panel` (`tomcat-panel.exe` en Windows).

### Ejecutables para Linux y Windows desde Linux

`scripts/build.sh` compila los ejecutables y los deja en `dist/`, con su versión en el nombre y un `SHA256SUMS.txt` para comprobar la copia:

| Opción | Qué compila |
|---|---|
| (ninguna) | Linux y Windows |
| `-l`, `--linux` | Linux, enlazado a la glibc del equipo donde compilas: solo corre en distribuciones con esa glibc o más nueva |
| `-m`, `--musl` | Linux estático: corre en cualquier distribución, también las antiguas. El recomendado para servidores |
| `-w`, `--windows` | Windows de 64 bits. Solo usa DLL que vienen con Windows: se copia y se ejecuta |
| `-a`, `--all` | Los tres |

Otras opciones: `-t` corre las pruebas antes y no compila si fallan; `-c` borra lo compilado para empezar de cero; `-s` no compila si hay cambios sin commit; `-o CARPETA` cambia la carpeta de salida; `-d` solo revisa qué está instalado y qué falta, sin compilar. Por ejemplo, `scripts/build.sh -m -w -t -s` para publicar una versión.

Antes de compilar revisa que esté todo lo necesario y muestra la lista completa de lo que falta, cada cosa con su comando para instalarla. Después revisa cada ejecutable: que sea del sistema correcto, qué glibc pide el de Linux, que el estático no dependa de bibliotecas del servidor y que el de Windows no pida DLL que Windows no trae.

Lo necesario, una sola vez:

```
rustup target add x86_64-pc-windows-gnu x86_64-unknown-linux-musl
sudo dnf install mingw64-gcc mingw64-winpthreads-static musl-gcc musl-devel   # Fedora
sudo apt install gcc-mingw-w64-x86-64 musl-tools                             # Debian o Ubuntu
```

### Desde Windows

`scripts\build.ps1` hace lo mismo en PowerShell 7 (`pwsh`), con las mismas opciones (`-l`, `-m`, `-w`, `-a`, `-t`, `-c`, `-s`, `-o`, o sus nombres largos `-Linux`, `-Musl`, …). Sin opciones compila solo Windows. `-d` (`-Doctor`) solo revisa qué está instalado y qué falta. El de Windows se compila con MSVC y la CRT estática (hacen falta las herramientas de C++ de Visual Studio); los de Linux, con [cargo-zigbuild](https://github.com/rust-cross/cargo-zigbuild) (`winget install zig.zig` y `cargo install --locked cargo-zigbuild`). Si hay WSL, prueba que los de Linux arranquen.

### Publicar una versión

`.github/workflows/release.yml` publica sola cada versión en GitHub. Sube la versión en `Cargo.toml` (y `Cargo.lock` con `cargo build`), haz el commit y crea el tag con el mismo número:

```
git tag v0.1.0
git push origin v0.1.0
```

GitHub Actions revisa que el tag coincida con `Cargo.toml`, corre las pruebas, compila los tres ejecutables (Linux, Linux estático y Windows), arranca cada uno con `--help` y crea el release con los archivos, `SHA256SUMS.txt` y las notas generadas desde los commits. Las versiones `0.x` y las que llevan guion (`v1.0.0-rc1`) salen como *prerelease*. Si algo falla, no se publica nada: borra el tag (`git push origin :v0.1.0` y `git tag -d v0.1.0`), corrige y vuelve a crearlo.

## Usar

```
tomcat-panel
```

1. La primera vez crea el usuario `admin` y muestra su contraseña en la terminal. Guárdala.
2. Abre http://127.0.0.1:9090 e inicia sesión. La primera vez que entra cada usuario, un tour corto muestra las partes del panel según su rol. Se puede saltar, y volver a ver en *Configuración → General*.
3. Agrega una instancia con la carpeta de Tomcat, por ejemplo `/opt/tomcat` o `C:\tomcat`.

| Opción | Para qué sirve |
|---|---|
| `--bind IP:PUERTO` | Dónde escucha. Por defecto `127.0.0.1:9090` |
| `--data CARPETA` | Dónde guarda su configuración. Por defecto `./panel-data` |
| `--key-file ARCHIVO` | Dónde está la clave con la que se cifran los secretos de `config.json`. Por defecto `panel-data/secret.key`, que se crea si no existe |
| `--trust-proxy` | Detrás de un proxy: toma la IP del cliente de `X-Forwarded-For` para el historial y el bloqueo |
| `--tls-cert ARCHIVO --tls-key ARCHIVO` | Sirve HTTPS con tu certificado y su clave privada (PEM) |
| `--tls-auto` | Sirve HTTPS con un certificado autofirmado que el panel genera y guarda en `panel-data/tls` |
| `--tls-name NOMBRE` | Con `--tls-auto`, otro nombre o IP que cubra el certificado. Se puede repetir |
| `--reset-password [USUARIO]` | Genera una contraseña nueva para ese usuario, o para el primer admin si no lo indicas. Reinicia el panel después |

Al entrar se abre *Inicio*: una tarjeta por instancia con su estado, versión, puertos, memoria y tiempo encendida, sus avisos y un botón para abrirla, más la actividad reciente del historial. *Configuración* tiene su propia página con secciones: General (tu cuenta y el tema), Usuarios del panel, Versiones de Tomcat e Historial.

Ejecuta el panel con el mismo usuario que ejecuta Tomcat. Con otro usuario puede no reconocer el proceso o no tener permiso sobre los archivos.

## Crear instancias desde el panel

*Configuración → Versiones de Tomcat* lista las versiones descargadas. Con *Descargar otra versión* el panel muestra la última de Tomcat 9, 10.1 y 11 publicada en Apache. Al descargar una, verifica su SHA-512 y la guarda en `panel-data/tomcat/VERSIÓN`. Una versión se puede borrar cuando ninguna instancia la usa. Cada versión descargada tiene un botón *Crear instancia*.

Con *Agregar instancia → Crear una nueva* eliges el nombre, la versión y, si quieres, un `JAVA_HOME`. El panel:

1. Comprueba que la Java sirva para esa versión: Tomcat 9 pide Java 8, 10.1 pide 11 y 11 pide 17.
2. Crea la carpeta de la instancia (`CATALINA_BASE`) en `panel-data/instances/ID`, con su `conf`, `logs` y `webapps`. Solo copia la app `manager`, que el panel usa para las sesiones y que Tomcat solo deja abrir desde este equipo. No copia `ROOT` ni los ejemplos: las apps se administran desde el panel.
3. Elige puertos libres desde el 8080 (HTTP) y el 8005 (apagado), sin repetir los de otras instancias. El puerto de apagado escucha solo en `127.0.0.1` y con una palabra aleatoria.
4. Crea en `tomcat-users.xml` el usuario `tomcat-panel`, con una clave aleatoria y los roles `manager-script` y `manager-jmx`, para que las sesiones funcionen sin configurar nada.

Una instancia encendida no se puede quitar: hay que detenerla antes, para que no quede un Tomcat corriendo que el panel ya no ve. Al quitar una instancia creada por el panel, puedes borrar también su carpeta. Las instancias registradas nunca se borran del disco. Si quitas una instancia creada por el panel sin borrar su carpeta, puedes volver a agregarla desde *Agregar instancia → Recuperar una instancia del panel*: vuelve con sus apps, su configuración, sus logs y el acceso al Manager. La versión de Tomcat no se elige: el panel la lee de `panel-instance.json`, una ficha que guarda en la carpeta al crear la instancia. Si la carpeta no la tiene, busca la versión en los logs (`Apache Tomcat/X.Y.Z`). Si tampoco hay logs, compara los archivos de `conf/` con los de cada versión descargada. Si no logra identificarla, o la versión no está descargada, no deja agregar la instancia.

El panel no deja reemplazar ni restaurar `manager` ni `host-manager`.

### Java descargada por el panel

Si el servidor no tiene Java, o tiene una que no sirve para la versión de Tomcat, *Configuración → Versiones de Tomcat y Java → Descargar Java* ofrece las versiones LTS de Eclipse Temurin (el JRE de Adoptium). El panel verifica su SHA-256 y la guarda en `panel-data/java/`. Después aparece como sugerencia en cada campo `JAVA_HOME`, al crear una instancia y en sus *Ajustes*. Una Java descargada se puede borrar cuando ninguna instancia la usa.

### Cambiar la versión de Tomcat de una instancia

En *Ajustes → Versión de Tomcat* se elige otra versión descargada, por ejemplo para pasar de 9.0.112 a 9.0.123 por un parche de seguridad, o de 9 a 10.1. Antes de aplicar, el panel muestra qué va a pasar:

- Los archivos de `conf/` que nunca se cambiaron pasan a los de la versión nueva; los que editaste se conservan como están.
- Las apps `manager` y `host-manager` se reemplazan por las de la versión nueva, conservando su `META-INF/context.xml` si lo cambiaste.
- Al pasar de Tomcat 9 a 10 o superior avisa qué apps usan `javax`, porque desde Tomcat 10 hace falta `jakarta` y esas apps dejan de funcionar.

Al aplicar guarda un respaldo de lo que cambia en `.panel-upgrade/FECHA-DE-a-A/` dentro de la instancia, vacía `work/` y ejecuta `configtest`. Si algo falla, deja todo como estaba.

No se puede con Tomcat encendido, ni si la Java de la instancia no alcanza para la versión nueva (Tomcat 10.1 pide Java 11 y Tomcat 11 pide Java 17), ni en un Tomcat que corre como servicio o que tiene Tomcat y su configuración en la misma carpeta, sin un `CATALINA_BASE` aparte.

## Acceso al Manager en una instancia existente

Al registrar un Tomcat existente, la casilla *Configurar el acceso al Manager* viene marcada: el panel crea su usuario en el mismo paso. Si la desmarcas, o escribes un usuario propio en *Opciones avanzadas*, no toca `tomcat-users.xml`. Después, en *Ajustes → Acceso al Manager* hay dos opciones:

- **Configurar automáticamente:** el panel agrega su usuario `tomcat-panel` a `conf/tomcat-users.xml`, junto con los roles que falten. Antes guarda una copia como `tomcat-users.xml.panel-FECHA.bak`. Si el usuario ya existía, solo cambia su clave. Hay que reiniciar Tomcat para que lo tome, y el usuario del panel necesita permiso para escribir ese archivo.
- **Escribir un usuario propio** que ya tenga el rol `manager-jmx`.

## Usuarios de Tomcat

En la pestaña *Usuarios* están los usuarios de `conf/tomcat-users.xml` y sus roles. Se pueden agregar, editar y quitar sin tocar el XML:

- Los roles de Tomcat (`manager-gui`, `manager-script`, `manager-jmx`, `manager-status`, `admin-gui` y `admin-script`) se marcan con casillas. Los roles propios de las apps se escriben aparte.
- Al editar un usuario, la clave vacía significa que no cambia. Se conservan los demás atributos, como `fullName`.
- El panel cambia solo la línea de ese usuario y declara los roles nuevos junto a los demás. Los comentarios y lo escrito a mano no se tocan.
- Cada cambio pasa por el mismo proceso que el editor: validación, respaldo en el historial y rechazo si el archivo cambió mientras tanto.
- Tomcat vuelve a leer los usuarios en unos segundos, sin reiniciar.
- El usuario con el que el panel lee las sesiones (`tomcat-panel` o el que configuraste) aparece protegido.
- Si un usuario tiene `manager-gui` junto con `manager-script` o `manager-jmx`, el panel avisa: Tomcat recomienda separarlos.

### Claves con hash

Tomcat trae las claves de `tomcat-users.xml` en texto plano. Si un Tomcat tiene un `CredentialHandler` en el `UserDatabaseRealm` de `server.xml`, las guarda con hash y las compara así, y el panel lo respeta.

- Si un Tomcat ya las guarda con hash, cada clave que agregues o cambies en *Usuarios* se guarda con el hash que use ese Tomcat. El panel sabe generar PBKDF2 con SHA-1, SHA-256 o SHA-512 (`SecretKeyCredentialHandler`), y SHA-256 o SHA-512 (`MessageDigestCredentialHandler`). Con otro tipo, como MD5, solo se pueden cambiar los roles, y las claves se cambian en la pestaña *Archivos*.

Una clave con hash ya no se puede leer: si alguien olvida la suya, se le pone otra. La del usuario `tomcat-panel` va con una sola iteración, porque es aleatoria y larga, y el panel entra al Manager a cada rato: así no le cuesta CPU a Tomcat en cada consulta. Al recuperar una instancia con hash, el panel le genera una clave nueva a su usuario.

Con autenticación BASIC, como la del Manager, Tomcat lee la clave en ISO-8859-1: una clave con tildes o ñ puede no funcionar desde `curl` o un script. Esto pasa igual con texto plano.

## Ajustes de una instancia

Todo lo configurable de una instancia está en su pestaña *Ajustes*:

- **General:** el nombre, las carpetas de Tomcat (`CATALINA_HOME` y `CATALINA_BASE`), el `JAVA_HOME` y el servicio del sistema. Las carpetas y el servicio solo se cambian con Tomcat detenido: si no, el panel dejaría de verlo y no podría detenerlo. Las carpetas de una instancia creada por el panel no se muestran, porque no se cambian a mano.
- **Puertos:** el de apagado y el de cada conector (HTTP, HTTPS, AJP). Se cambian en `conf/server.xml` tocando solo el número, con el mismo respaldo e historial que el editor. Si un conector HTTP redirige al puerto HTTPS que cambia, su `redirectPort` también se actualiza. El panel no deja repetir un puerto dentro de la instancia, ni usar el del panel o el de otra instancia, y avisa si el puerto nuevo ya lo ocupa otro programa. El puerto de apagado solo se puede cambiar con Tomcat detenido: encendido escucha en el anterior y ya no se podría detener.
- **Recuperación:** reiniciar Tomcat si se cae y encenderlo al iniciar el panel. Se explica en [Recuperación automática](#recuperación-automática).
- **Limpieza:** cuánto ocupan `logs/`, `work/` y `temp/`, borrar solos los logs viejos y vaciar `work/` y `temp/`. Se explica en [Limpiar logs, work y temp](#limpiar-logs-work-y-temp).
- **Memoria de Java:** memoria inicial (`-Xms`) y máxima (`-Xmx`) en MB, con accesos rápidos y la memoria total del servidor, y las demás opciones de Java (por ejemplo `-Dfile.encoding=UTF-8`). El panel las pasa como `CATALINA_OPTS` al iniciar. Con Tomcat encendido muestra el `-Xmx` con el que corre. Si `bin/setenv` también define la memoria, lo avisa. En los Tomcat que corren como servicio se configura en el servicio.
- **Variables de entorno:** ver la sección siguiente.
- **Acceso al Manager:** el usuario con el que el panel lee las sesiones (ver abajo).
- **Quitar la instancia** del panel.

Los puertos y las opciones de Java se aplican al reiniciar, y el panel ofrece hacerlo.

## Variables de entorno y secretos

En *Ajustes → Variables de entorno* se definen variables para cada instancia. El panel se las pasa al proceso de Tomcat al iniciarlo, y las apps las leen con `System.getenv("NOMBRE")`. Sirven para lo que cambia entre servidores, como la dirección y la clave de la base de datos, sin escribirlo en los archivos ni en el WAR.

- Una variable marcada como **secreta** no se vuelve a mostrar: su valor nunca llega al navegador ni al historial, que solo anota qué nombres se agregaron, cambiaron o quitaron. Para cambiarla se escribe el valor nuevo. Para que deje de ser secreta hay que escribirla otra vez.
- *Pegar varias* acepta un bloque `NOMBRE=valor`, como un archivo `.env`.
- No se pueden usar los nombres que ya definen el panel o los scripts de Tomcat (`CATALINA_*`, `JAVA_HOME`, `JAVA_OPTS`, `CLASSPATH`, `PATH` y otras).
- Si `bin/setenv` define la misma variable, gana la de setenv, y el panel lo avisa.
- Se aplican al iniciar o reiniciar Tomcat desde el panel. En los Tomcat que corren como servicio se configuran en el servicio.
- Los secretos se guardan cifrados en `panel-data/config.json` (ver [Secretos cifrados](#secretos-cifrados)); las demás variables, en texto plano. Tomcat las recibe descifradas en su entorno: quien pueda ver el entorno de ese proceso las puede leer.
- No se guardan en la carpeta de la instancia: si quitas una instancia y la recuperas, hay que volver a escribirlas.

### Secretos cifrados

La contraseña del Manager de cada instancia y las variables secretas se guardan cifradas en `panel-data/config.json`, con AES-256-GCM. El panel las descifra solo en memoria, al arrancar.

- La clave está en `panel-data/secret.key`, legible solo por el usuario del panel. Se crea sola en el primer arranque.
- Con `--key-file ARCHIVO` se guarda en otro lado, por ejemplo en `/etc/tomcat-panel/secret.key`, fuera de la carpeta que respaldas o copias. Así, un `config.json` copiado no revela nada sin la clave.
- Al actualizar el panel, los secretos que estaban en texto plano se cifran en el primer arranque, y el panel lo avisa en la terminal.
- **Respalda la clave aparte.** Sin ella, el panel no arranca: avisa que falta y no genera otra encima, para no perder los secretos. Para recuperarlos, restaura el archivo o indica dónde está con `--key-file`.
- Cada valor cifrado está atado a su instancia y a su campo: copiado a otro lugar del archivo, no se descifra.

Esto protege `config.json` cuando sale del servidor: un respaldo, un adjunto o una captura. Quien tenga acceso al usuario del sistema con el que corre el panel puede leer la clave y los secretos.

## Archivos de configuración

La pestaña *Archivos* de cada instancia abre los archivos en solo lectura. Al abrir `tomcat-users.xml`, `server.xml` o `setenv`, indica qué pestaña cubre lo común: *Usuarios* o *Ajustes*. Para lo que los formularios no cubren (HTTPS, recursos de base de datos, valves, logging) está el botón *Editar*. La primera vez avisa que es edición avanzada. Se pueden editar:

- los archivos de `conf/` (`server.xml`, `tomcat-users.xml`, `context.xml`, `web.xml`, `logging.properties`, entre otros);
- el contexto de cada app (`conf/Catalina/localhost/*.xml`);
- `bin/setenv.sh`, o `bin/setenv.bat` en Windows, que se crea si no existe.

Al guardar, el panel:

1. Muestra las diferencias con la versión guardada.
2. Revisa que el XML sea válido. Si hay un error, lleva el cursor a esa línea. En `server.xml` revisa además que tenga `Service`, `Engine`, `Host` y conectores, sin puertos repetidos. Aplica las mismas reglas que los formularios: con Tomcat encendido no deja cambiar el puerto de apagado, y no deja quitar el usuario con el que el panel entra al Manager.
3. No guarda si alguien cambió el archivo en disco desde que lo abriste.
4. Guarda la versión anterior en `CATALINA_BASE/panel-backups/.conf/` con permiso 600. Conserva las últimas 30 de cada archivo, que se pueden recuperar desde *Historial*.
5. Escribe sobre el mismo archivo, de modo que no cambian su dueño ni sus permisos. También respeta la codificación (UTF-8 o ISO-8859-1) y los fines de línea (LF o CRLF).

Tomcat vuelve a leer solo, en unos segundos, `tomcat-users.xml`, `conf/web.xml` y los contextos de las apps. Si cambias `conf/web.xml`, recarga todas las apps. Para el resto de los archivos hay que reiniciar, y el panel lo avisa.

Quien edita `server.xml` o `setenv` puede ejecutar cualquier programa en el servidor. Por eso el acceso al panel debe estar limitado a administradores.

El editor colorea cada archivo según su tipo: XML, `.properties`, `setenv.sh` y `setenv.bat`, y `.policy`. Un archivo de más de 300 KB se muestra sin colores, para que escribir siga siendo fluido.

**Buscar** (o Ctrl+F con la pestaña Archivos abierta) marca todas las coincidencias en el archivo y muestra cuántas hay. Enter, F3 o las flechas pasan a la siguiente; Mayús+Enter vuelve a la anterior. Se puede distinguir mayúsculas. En modo edición aparece también **Reemplazar**, de una en una o todas a la vez, y Ctrl+Z lo deshace. Lo reemplazado pasa por la misma revisión antes de guardar.

### Comprobar la configuración

Antes de cada reinicio, el panel ejecuta `catalina configtest`: Tomcat lee `server.xml` y `setenv` en un proceso aparte, sin arrancar, y dice si podría iniciar. Si la configuración tiene errores, el reinicio se cancela antes de detener Tomcat, que sigue funcionando como estaba, y el aviso muestra lo que dijo Tomcat. Lo mismo pasa al desplegar un WAR que necesita reiniciar.

Detecta, por ejemplo, una etiqueta mal escrita o una clase que no existe en `server.xml`, un error de sintaxis en `setenv.sh` o una opción de Java no válida, como `-Xmx512q`. No revisa las apps ni las opciones de Java de la pestaña Ajustes (`CATALINA_OPTS`), porque Tomcat no las usa en esta comprobación.

- **Ver server.xml** (o **Ver setenv.sh**) abre el archivo en la línea del error, cuando Tomcat la dice.
- **Reiniciar sin comprobar** reinicia de todos modos, por si el aviso no aplica. Si el error es real, Tomcat se detiene y no vuelve a arrancar hasta que lo corrijas.
- **Comprobar configuración**, en la pestaña Archivos, hace la misma prueba a pedido, por ejemplo después de editar `server.xml`. La pueden usar operadores y administradores.

Si Tomcat corre como servicio y el panel no encuentra Java para la comprobación, el reinicio sigue sin comprobar y lo anota en los pasos.

### Archivos de tus apps en conf/

Muchas apps leen su configuración de un archivo en `conf/` de Tomcat, por ejemplo `conf/miapp.properties`. En *Archivos* están *Nuevo archivo* y *Subir archivo*:

- **Nuevo archivo** lo crea vacío en `CATALINA_BASE/conf/` y lo abre para escribirlo.
- **Subir archivo** sube uno de tu equipo tal cual, byte por byte, sin cambiar su codificación. Si ya existe uno con ese nombre, carga lo subido en el editor para que revises las diferencias antes de guardar.
- Se aceptan `.properties`, `.xml`, `.policy`, `.json`, `.yml`, `.yaml`, `.conf`, `.ini` y `.txt`, de hasta 2 MB.
- Un `.properties` nuevo se guarda en ISO-8859-1, que es como Java lo lee con `Properties.load` y un `FileInputStream`. Una letra que no cabe en ISO-8859-1 se escribe como `\uXXXX`.
- Aparecen en el grupo *Tus archivos*. A diferencia de los de Tomcat, se pueden borrar, y queda una copia en su historial.
- Tomcat no los lee: los lee tu app. Si la app los carga solo al iniciar, basta con reiniciar esa app.

Si la app no encuentra el archivo, el error dice qué ruta busca. Tiene que coincidir con la carpeta `conf/` de la instancia, que el diálogo de *Nuevo archivo* muestra completa. Las instancias creadas por el panel tienen su propio `CATALINA_BASE`. Si la app busca en `CATALINA_HOME`, el archivo tiene que estar en la carpeta de la versión de Tomcat.

## Varias instancias

- **Cada una con su Tomcat completo:** registra la carpeta de cada una.
- **Binarios compartidos:** usa la misma carpeta de Tomcat y pon en *Opciones avanzadas* el `CATALINA_BASE` de cada una.

Cada instancia necesita puertos propios en `conf/server.xml`, incluido el de apagado (8005). El panel avisa si dos comparten alguno.

## Usuarios del panel

Cada persona entra con su usuario. Hay tres roles:

| Rol | Qué puede hacer |
|---|---|
| Solo lectura | Ver las instancias, las apps, las sesiones, los logs (y descargarlos) y el historial |
| Operador | Además, iniciar, detener y reiniciar Tomcat y las apps, desplegar y restaurar WAR, quitar apps (con respaldo), cerrar sesiones y ver los archivos de configuración |
| Admin | Todo: agregar, crear y configurar instancias, editar archivos, usuarios de Tomcat y variables, descargar versiones, borrar para siempre (también logs y el contenido de `work/` y `temp/`), administrar los usuarios del panel y los tokens de despliegue |

- Los usuarios se administran en *Configuración → Usuarios del panel*. Al crear un usuario o restablecer su contraseña, el panel genera una contraseña temporal y la muestra una sola vez. Al entrar, el usuario tiene que cambiarla antes de usar el panel.
- Cada uno cambia su contraseña en *Configuración → General → Cambiar mi contraseña*, con al menos 10 caracteres. Al cambiarla se cierran sus otras sesiones.
- Siempre queda al menos un admin activo, y nadie puede borrarse ni desactivarse a sí mismo.
- Una cuenta se puede **desactivar** sin borrarla, desde *Acciones*. No puede entrar y se cierran sus sesiones, pero conserva su rol hasta que se active otra vez. El aviso de cuenta desactivada solo aparece al escribir la contraseña correcta, así no delata qué cuentas existen. `--reset-password` activa de nuevo la cuenta que restablece.
- Las acciones delicadas piden **otra vez la contraseña**, aunque la sesión esté abierta: detener, reiniciar o forzar el cierre de Tomcat, quitar una instancia, borrar una app para siempre, borrar un archivo de configuración, borrar logs, vaciar `work/` y `temp/`, cambiar variables de entorno y cualquier cambio en los usuarios del panel. Después no se vuelve a pedir durante 5 minutos. Los fallos cuentan para el mismo bloqueo que el inicio de sesión.
- Para quitar una instancia, borrar una app para siempre o borrar un usuario del panel hay que **escribir su nombre**.
- La sesión se cierra tras 30 minutos sin actividad. Las consultas automáticas de la interfaz no cuentan: solo cuentan los clics, las teclas y las acciones.
- 5 intentos fallidos con un mismo usuario desde una misma IP bloquean esa combinación 15 minutos; 20 fallos desde una IP la bloquean entera. Así nadie puede bloquear tu cuenta desde otra máquina.
- El historial anota la IP de cada acción. Detrás de un proxy, arranca el panel con `--trust-proxy` para que tome la IP del cliente de `X-Forwarded-For`; sin proxy no lo uses, porque cualquiera podría escribir ese encabezado.
- El servidor revisa el rol en cada petición. La interfaz oculta lo que el rol no puede usar, pero no es lo que protege.
- El historial del panel y el de despliegues anotan quién hizo cada acción. Los intentos fallidos de inicio de sesión quedan con el nombre que se escribió.
- El operador puede ver los archivos de configuración, incluido `tomcat-users.xml` con sus contraseñas, y puede desplegar un WAR, que ejecuta código en el servidor. Da ese rol solo a quien confíes el servidor. Lo mismo vale para un [token de despliegue](#desplegar-desde-cicd-con-un-token). Ese código corre con el usuario del sistema que ejecuta Tomcat. Cuando el panel inicia Tomcat, es el mismo usuario del panel, y ese código podría leer `panel-data/`, con la clave de los secretos y las cuentas del panel. Si los operadores o los tokens no tienen que llegar a eso, deja Tomcat como servicio del sistema con su propio usuario (por ejemplo `User=tomcat` en `systemd`), que el panel controla igual (ver [Tomcat que ya corre como servicio](#tomcat-que-ya-corre-como-servicio)), y deja `panel-data/` legible solo por el usuario del panel.

Al actualizar desde una versión sin usuarios, la contraseña de siempre pasa al usuario `admin`.

## Historial del panel

*Configuración → Historial* muestra cada acción: fecha, usuario, IP, instancia, resultado y detalle.

- Se filtra por fechas, usuario, instancia, resultado y texto. El filtro corre en el servidor y busca en todos los meses guardados. La tabla muestra hasta 500 eventos, los más recientes.
- *Exportar CSV* descarga lo que coincide con los filtros, sin límite. El archivo va en UTF-8 con BOM para que Excel lea bien las tildes. Un valor que empieza con `=`, `+`, `-` o `@` se guarda con un apóstrofo delante, para que la hoja de cálculo no lo ejecute como fórmula. Cada exportación queda en el historial.
- Se guarda un archivo por mes en `panel-data/audit/AAAA-MM.log`. Al actualizar desde una versión anterior, el `audit.log` único se reparte por mes al arrancar.
- Un admin elige cuánto se guarda: siempre (por defecto) o 3, 6, 12, 24 o 36 meses. Acortarlo borra al momento los meses anteriores y pide la contraseña. Después, cada mes nuevo borra el más viejo.
- Solo un admin ve los movimientos de todos. Un operador o un visor ve, y exporta, solo los suyos; en *Inicio* aparece como *Tu actividad reciente*.

## Recuperación automática

En *Ajustes → Recuperación* de cada instancia (solo admins) hay dos opciones, apagadas por defecto:

- **Reiniciar si se cae:** si Tomcat se detiene sin que nadie lo pida desde el panel, el panel lo vuelve a iniciar. Lo nota en unos 20 segundos y comprueba la configuración antes de iniciarlo. Si no queda encendido, lo intenta otra vez al minuto, hasta 3 veces en 15 minutos. Después se rinde y avisa, hasta que alguien inicie la instancia. Detenerla desde el panel corta los reintentos.
- **Encender al iniciar el panel:** al arrancar, el panel enciende las instancias marcadas que estén apagadas, de a una.

Cada intento queda en el historial como usuario `sistema`, y las alertas avisan de la caída, de cuando vuelve y de cuando el reinicio se rinde.

Para que un Tomcat vuelva solo después de un reinicio del servidor, el panel tiene que arrancar con el equipo: mira [Dejarlo como servicio](#dejarlo-como-servicio). Un Tomcat que corre como servicio del sistema no lo necesita, porque lo inicia el propio sistema.

## Alertas

En *Configuración → Alertas* (solo admins) se elige por dónde llegan los avisos y cuáles. Hay dos canales, que se pueden usar a la vez; cada uno tiene su interruptor y su botón de prueba. El interruptor general *Enviar alertas* no se puede encender hasta que haya al menos un canal activo y completo.

### Correo

- **Servidor SMTP:** dirección, puerto, cifrado (STARTTLS en el 587, TLS en el 465 o sin cifrar), usuario y contraseña si el servidor los pide, y remitente. Sin cifrar solo conviene con un servidor en el mismo equipo o la red interna.
- **Destinatarios:** uno por línea, también con nombre (`Ana Pérez <ana@empresa.com>`).

### Webhook: Slack, Teams u otro sistema

Se pega la URL del webhook y se elige el servicio, porque cada uno espera otra forma de mensaje:

- **Slack:** un *Incoming Webhook* del canal (`https://hooks.slack.com/services/…`). El mensaje va con el título en negrita.
- **Microsoft Teams:** un flujo de *Flujos de trabajo* (Workflows) con el desencadenador «Al recibir una solicitud de webhook de Teams», por ejemplo la plantilla «Enviar alertas webhook a un canal». El panel manda una Adaptive Card. Los webhooks viejos de conectores (`webhook.office.com`) Microsoft los retiró en 2026 y ya no funcionan.
- **Otro: JSON propio:** un `POST` con `{"source": "tomcat-panel", "event", "instance", "title", "text", "host", "time"}`. `event` es `down`, `start`, `deploy`, `disk` o `test`.

### Qué avisa

Por todos los canales activos:

- un Tomcat encendido se detuvo sin que nadie lo pidiera desde el panel, y otro aviso cuando vuelve;
- iniciar o reiniciar desde el panel falló;
- un despliegue o una restauración falló;
- el disco de una instancia o de `panel-data` pasa del límite (90 % por defecto).

El panel revisa las instancias cada 20 segundos, el disco cada 5 minutos y los certificados HTTPS cada 6 horas. Detener, reiniciar o desplegar desde el panel no cuenta como caída. El mismo aviso no se repite en 10 minutos, y un disco que sigue lleno se recuerda una vez al día. Cada envío, por cada canal, queda en el historial como usuario `sistema`, con su resultado.

Los botones de prueba usan lo que está en el formulario, sin guardarlo, y muestran en la tarjeta del canal el error con una pista si falla. Cambiar la configuración o enviar una prueba pide la contraseña otra vez.

La contraseña SMTP, la URL del webhook (lleva el token del canal) y el token del bot se guardan cifrados con los demás secretos y no vuelven al navegador: para cambiarlos se escribe otro. Tampoco aparecen en los errores ni en el historial, que solo muestran el servidor del webhook y el número del chat.

## Métricas

La pestaña *Métricas* de cada instancia muestra tres gráficas, CPU, memoria y sesiones, de la última hora, las últimas 6 o las últimas 24 horas. Las ven todos los roles.

- El panel toma una muestra cada 15 segundos mientras Tomcat está encendido. Los tramos en que estuvo apagado quedan como un hueco. Con Tomcat detenido las gráficas se ocultan, para que las últimas muestras no hagan pensar que sigue encendido.
- **CPU** es el porcentaje de todo el servidor: 100 % es todos los núcleos ocupados.
- **Memoria** es la que usa el proceso de Java en el sistema (RSS): el heap más lo que Java necesita aparte, así que puede pasar del `-Xmx`. La línea punteada marca ese `-Xmx`.
- **Sesiones** es el total de sesiones abiertas en las apps. El panel las pide al Manager una vez por minuto, así que hace falta el acceso al Manager configurado. Pasando el mouse se ve cuántas tenía cada app en ese momento, y debajo hay una tabla con el valor actual, el promedio y el máximo de cada una. En rangos largos cada punto es el máximo de su tramo.
- Arriba de cada gráfica están el valor actual, el promedio y el máximo del rango. Pasando el mouse se ve cada muestra, y *Ver los datos como tabla* las lista todas.
- El historial se guarda en `panel-data/metrics.json` cada minuto y al cerrar el panel, así sobrevive a un reinicio. Guarda como máximo las últimas 24 horas.
- Un Tomcat de Windows instalado como servicio no corre como `java.exe` con `catalina.base`, así que el panel no lo encuentra y no muestra sus métricas.

### Recursos: todas las instancias juntas

La página *Recursos*, debajo de *Inicio* en el menú, compara todas las instancias, en el mismo rango de 1, 6 o 24 horas:

- **Memoria:** las instancias apiladas, así se ve cuánto ocupa cada una y el total, junto a la memoria del servidor.
- **CPU:** una línea por instancia.
- Cada instancia tiene siempre el mismo color, según su lugar en la lista, con leyenda y su nombre en el globo al pasar el mouse. Desde la séptima, las que siguen se suman en «Otras». *Ver los datos como tabla* muestra el valor actual y el máximo de cada una.

## Consola

La pestaña *Consola* muestra los logs de la instancia en vivo. Primero se elige el tipo de log: la consola de Tomcat, `catalina`, los errores de las apps (`localhost`), los accesos, el Manager… Si ese tipo rota por día, aparece una segunda lista con las fechas, con la más reciente primero.

Cada mensaje del log se muestra como un bloque, junto con las líneas que le siguen. Así una excepción se ve entera, con su traza:

- Los errores se marcan en rojo y los avisos en amarillo. Una excepción lleva además un borde a la izquierda, y sus `Caused by:` van en negrita.
- De cada parte de la traza se ven las primeras 4 líneas `at …`; el resto se abre con *Ver la traza completa*.
- **Solo errores** deja a la vista solo los errores y las excepciones, y al lado dice cuántos hay.
- **Siguiente error** y **Anterior** saltan de un error al otro. Con el foco en la consola, también con las teclas `N` y `Mayús + N`.
- **Pausar** deja quieta la consola para leer: las líneas nuevas se guardan y el botón dice cuántas llegaron. Al reanudar se agregan.
- El filtro de texto busca en el mensaje entero: filtrar por `SQLException` muestra la excepción completa, no solo la línea del `Caused by`.

*Descargar* baja el archivo completo que está abierto, no solo las líneas que se ven. *Todos los archivos* lista lo que hay en `logs/`, con su fecha y tamaño, también los logs viejos comprimidos (`.gz` o `.zip`), que no se pueden ver en la consola pero sí descargar. Cada descarga queda en el historial. Lo que Tomcat escriba mientras se descarga queda para la próxima.

### Limpiar logs, work y temp

Tomcat no borra sus logs: `catalina.AAAA-MM-DD.log`, los de accesos y los demás se acumulan cada día hasta llenar el disco. Solo un admin puede borrarlos, y el panel pide la contraseña otra vez:

- En *Todos los archivos* se eligen uno por uno, o se borran todos los que lleven más de cierto número de días sin cambios.
- En *Ajustes → Limpieza* se pueden borrar solos: se elige cuántos días se guardan y el panel lo revisa cada hora. Lo que borra queda en el historial como usuario `sistema`.

Nunca se borra un log que Tomcat puede estar escribiendo: los que no llevan fecha en el nombre (`catalina.out`, la consola del panel) y los que cambiaron en las últimas 24 horas. Para que `catalina.out` no crezca sin fin en Linux, rótalo con `logrotate` (`copytruncate`).

*Ajustes → Limpieza* también vacía `work/` y `temp/`. `work/` guarda las JSP compiladas, y vaciarlo arregla páginas que no se actualizan; `temp/`, los archivos temporales. Solo se puede con Tomcat detenido, y también la otra instancia, si alguna usa la misma carpeta. Las carpetas quedan, vacías, y Tomcat las vuelve a llenar.

## Cómo despliega un WAR

1. Sube el archivo y lo revisa, sin tocar Tomcat.
2. Pide confirmación. El diálogo dice si se puede sin reiniciar Tomcat y, si no, por qué.
3. Guarda la versión actual en `panel-backups/APP/FECHA` dentro de la instancia.
4. Cambia la app de una de dos formas:
    - **Sin reiniciar Tomcat** (lo normal): reemplaza el WAR de una vez, sin borrarlo antes. Tomcat recarga solo esa app en unos segundos, y las demás apps siguen funcionando. El panel sigue la carga por JMX y después comprueba que la app responda. Si la versión nueva no arranca, pone de vuelta la anterior, también sin reiniciar.
    - **Reiniciando Tomcat**, como antes: detiene Tomcat, mueve el WAR y la carpeta actuales al respaldo, coloca el nuevo y lo inicia. Si falla, ofrece volver a la versión anterior.
5. Restaurar un respaldo sigue el mismo camino.

Para desplegar sin reiniciar, el panel necesita:

- el acceso al Manager (*Ajustes → Acceso al Manager*), para saber cuándo terminó de cargar la app;
- `autoDeploy="true"` en el `Host` de `server.xml`, que es el valor de Tomcat;
- que la app esté desplegada como WAR y no solo como carpeta.

Si falta alguna, o algo falla antes de tocar la app, reinicia Tomcat como antes y lo anota en los pasos.

Al recargar sin reiniciar, Tomcat vuelve a expandir el WAR: los archivos que la app haya guardado dentro de su carpeta expandida se pierden. El contexto de la app en `conf/Catalina/localhost/APP.xml` se conserva, y el panel guarda una copia en el respaldo.

- Se guardan los últimos 5 respaldos de cada app, o los que elijas en *Ajustes → Respaldos de las apps*. Los más antiguos se borran.
- La carpeta expandida se reemplaza. Si tu app guarda archivos de usuarios ahí dentro, no pasan a la versión nueva.
- Los respaldos no incluyen la base de datos.
- Para actualizar una app usa su botón *Actualizar*: conserva el nombre aunque el archivo se llame distinto. *Subir WAR nuevo* usa el nombre del archivo, y si ya hay una app con ese nombre lo avisa antes de reemplazarla.

## Desplegar desde CI/CD con un token

Para desplegar desde Jenkins, GitHub Actions u otro CI/CD sin usuario ni contraseña. En *Configuración → Tokens de despliegue*, solo para admin:

- Cada token tiene un nombre y las instancias en las que puede desplegar, o todas.
- Solo sirve para desplegar WAR: no puede iniciar, detener ni cambiar nada más.
- Se muestra una sola vez, al crearlo. El panel guarda solo su SHA-256.
- La tabla muestra cuándo se usó por última vez. *Revocar* lo deja sin efecto al momento.
- Crear y revocar piden confirmar la contraseña.

Para desplegar, manda el WAR con `PUT` (o `POST`) a `/api/deploy/ID_DE_LA_INSTANCIA?app=NOMBRE`:

```sh
curl --fail-with-body -X PUT \
  -H "Authorization: Bearer $PANEL_TOKEN" \
  --data-binary @target/mi-app.war \
  "https://panel.ejemplo.com/api/deploy/ID_DE_LA_INSTANCIA?app=mi-app"
```

El ejemplo con el ID de cada instancia aparece al crear el token.

- El despliegue sigue el mismo camino que *Actualizar*: revisa el WAR, guarda un respaldo, despliega sin reiniciar si se puede y comprueba que la app responda.
- **Si falla, vuelve solo a la versión anterior,** porque en un CI nadie puede pedirlo a mano. Con `&rollback=false` deja la app como quedó.
- La respuesta llega cuando termina, en JSON con el resultado y los pasos: HTTP 200 si salió bien, 500 si falló. Con `--fail-with-body`, el paso del CI falla y muestra el motivo.
- Con `&wait=false` responde enseguida con HTTP 202, sin esperar el resultado.
- `&file=mi-app-1.2.war` es el nombre del archivo que se anota en el historial.
- Si la instancia ya tiene otra operación en curso, responde HTTP 409. Si Tomcat está detenido, también 409: el panel no despliega sin poder comprobar la app.
- Todo queda en el historial del panel y en el de la app, con el usuario `token:NOMBRE`. Si las alertas están activadas, un despliegue fallido avisa por correo como cualquier otro.
- Un token equivocado cuenta como intento fallido: 20 desde la misma IP la bloquean un rato.

Desde fuera del servidor, el panel tiene que estar accesible con HTTPS (mira *Acceso desde otro equipo*): el token viaja en cada petición.

### En varias instancias a la vez

Para desplegar el mismo WAR en varias instancias con un solo envío, manda el WAR a `/api/deploy` (sin ID) con los IDs separados por comas, en el orden en que se despliegan:

```sh
curl --fail-with-body -X PUT \
  -H "Authorization: Bearer $PANEL_TOKEN" \
  --data-binary @target/mi-app.war \
  "https://panel.ejemplo.com/api/deploy?app=mi-app&instances=ID_PRUEBAS,ID_PRODUCCION"
```

- Va de una en una: no empieza la siguiente hasta que la anterior termina.
- Si una falla, vuelve sola a su versión anterior y **las que siguen no se tocan**. Con `&stop_on_error=false` sigue con las demás.
- La respuesta trae el resultado de cada instancia: `ok`, `warn`, `error` o `skipped` (sin desplegar). HTTP 200 si todas salieron bien, 500 si alguna no.
- El token tiene que poder desplegar en todas las instancias de la lista; si no, no despliega en ninguna.
- `&rollback=false`, `&wait=false` y `&file=` funcionan igual que con una sola.

En GitHub Actions, guarda el token como secret del repositorio y úsalo en un paso:

```yaml
- name: Desplegar en Tomcat
  run: |
    curl --fail-with-body -X PUT \
      -H "Authorization: Bearer ${{ secrets.PANEL_TOKEN }}" \
      --data-binary @target/mi-app.war \
      "https://panel.ejemplo.com/api/deploy/ID?app=mi-app"
```

En Jenkins, guárdalo como credencial *Secret text* y úsalo con `withCredentials([string(credentialsId: 'panel-token', variable: 'PANEL_TOKEN')]) { sh '...' }`.

## Desplegar en varias instancias desde el panel

*Inicio → Desplegar en varias*, o *Más → Desplegar en varias instancias…* en una app, para operador o admin:

1. Eliges el WAR y el nombre de la app. Si la app ya existe en una instancia, se actualiza; si no, se crea.
2. El panel lo sube una sola vez y muestra cada instancia que puedes ver: si está encendida, qué versión de la app tiene y los avisos del WAR para su versión de Tomcat (por ejemplo, `javax` en un Tomcat 10). Vienen marcadas las encendidas que ya tienen la app.
3. Ordenas las instancias con las flechas: se despliega de arriba abajo, una tras otra. Conviene poner primero la de pruebas.
4. Dos opciones, marcadas por defecto: *Detenerse si una falla* (las que siguen no se tocan) y *Si falla, volver solo a la versión anterior*.
5. El avance se ve instancia por instancia. Se puede cerrar la ventana: sigue en segundo plano, y cada despliegue y el resumen quedan en el historial.

## Reiniciar, detener y quitar una app

Cada app tiene *Reiniciar*, *Actualizar* y *Archivos* a la vista, y en *Más* lo que se usa menos: *Detener* o *Iniciar*, *Historial y versiones* y *Quitar*.

- **Reiniciar** recarga solo esa app con el Manager de Tomcat (`/manager/text/reload`), sin reiniciar Tomcat ni tocar las demás. Necesita el acceso al Manager con el rol `manager-script`, que el usuario `tomcat-panel` ya tiene.
- **Archivos** sube, edita o borra archivos sueltos de la carpeta de la app, como parche: una clase en `WEB-INF/classes`, una JSP o un `.properties`. El diálogo ocupa casi toda la pantalla. Se recorren las carpetas de la app, o se busca en toda la app por nombre y, con *También dentro de los archivos*, por texto: cada resultado muestra las líneas donde aparece, y un clic abre el archivo en esa línea. Se eligen uno o varios archivos y se suben a la carpeta abierta. Los archivos de texto de hasta 2 MB, como un `.js` o una JSP, también se editan ahí mismo, con números de línea, colores (JSP y HTML, JavaScript, CSS, Java, XML, JSON, los `.jrxml` de JasperReports y `.properties`) y buscar y reemplazar (Ctrl+F): antes de guardar se ven las diferencias, se respeta el fin de línea de Windows y, si alguien cambió el archivo mientras tanto, no se pisa. Cada archivo se puede borrar. Antes de reemplazar, editar o borrar un archivo se guarda una copia en `panel-backups/.patches/APP/FECHA/` de la instancia, con la misma ruta, y queda anotado en el historial del panel. En *Respaldos* se ven esas copias, de la más nueva a la más vieja, y se restaura un archivo o todos los de un mismo cambio, también uno que se borró. Antes de restaurar, lo que hay en la app se respalda, así que restaurar también se deshace. Se guardan los últimos 50 cambios por app, y se borran con la app si se borra para siempre. Las clases y los `.jar` se cargan al reiniciar la app, y el diálogo ofrece hacerlo. Las JSP y los archivos estáticos se ven al momento. Lo pueden hacer el operador y el admin, también con Tomcat detenido. Solo sirve si la app tiene su carpeta expandida en `webapps`. Desplegar un WAR nuevo borra estos cambios.
- **Quitar** mueve el WAR y la carpeta de la app a un respaldo, y Tomcat la descarga en unos segundos. Funciona también con Tomcat detenido. Si tiene sesiones activas, el panel lo avisa antes de confirmar. La app sale de la lista principal y pasa a *Quitadas*, junto a *Subir WAR nuevo*. Desde ahí se puede restaurar cualquiera de sus respaldos o borrarla para siempre.
- **Borrar para siempre**, una casilla al quitar, borra el WAR, la carpeta y todos los respaldos de la app, sin pasar por *Quitadas*.
- **Detener** apaga solo esa app con el Manager: deja de responder, pero Tomcat y las demás siguen funcionando. En la lista aparece como *Detenida*, y desde *Más → Iniciar* vuelve. Si Tomcat se reinicia, la app inicia sola.
- Si Tomcat no tiene cargada una app que está en `webapps` (por ejemplo, porque falló al iniciar), aparece como *No cargó*.
- `manager` y `host-manager` no se reinician, detienen ni quitan desde el panel.

## Historial de despliegues

*Más → Historial y versiones* muestra:

- **Versiones guardadas:** los respaldos, con su versión, archivo y tamaño. Cada uno se puede *Restaurar*, *Descargar* como WAR o *Borrar*.
- **Respaldar ahora** guarda una copia de la versión instalada sin desplegar nada, por ejemplo antes de tocar algo a mano.
- **Despliegues:** cada despliegue, restauración y quitada, con la fecha, el archivo, la versión, si fue sin reiniciar o reiniciando Tomcat, y el resultado.

La versión se lee del WAR: la de Maven (`META-INF/maven/.../pom.properties`) o, si no hay, `Implementation-Version` de `MANIFEST.MF`. Si el WAR no declara ninguna, se muestran el comienzo de su SHA-256 y el nombre del archivo. La versión instalada aparece también bajo el nombre de la app.

El historial se guarda en `CATALINA_BASE/panel-backups/.deploys/APP.jsonl`, con las últimas 200 entradas, y cada respaldo guarda en `version.json` qué versión contiene. *Borrar para siempre* borra también el historial de la app.

### Respaldos de las apps

En *Ajustes → Respaldos de las apps* de cada instancia:

- **Respaldos por app:** entre 1 y 50; por defecto 5. Si lo bajas, el panel pide confirmar y borra enseguida los más viejos que sobren.
- **Cuánto ocupan:** cada app con su cantidad de respaldos y su tamaño, ordenadas de la que más ocupa a la que menos.

Quién puede hacer qué:

- *Respaldar ahora* y *Descargar* son de operador. Un respaldo descargado lleva el código de la app y lo que tenga adentro, por eso un visor no lo baja.
- *Borrar* un respaldo y cambiar cuántos se guardan son de admin, y borrar pide confirmar la contraseña.
- Si el respaldo tiene solo la carpeta de la app, sin el WAR, el panel la empaqueta en un WAR al descargarla.

## Exportar e importar la configuración

*Configuración → Exportar e importar*, solo para admin, sirve para mover el panel a otro servidor o recuperarlo si este falla.

- **Exportar** descarga un archivo JSON con las instancias y sus ajustes y variables, los usuarios del panel, las alertas y los tokens de despliegue (solo su SHA-256: siguen funcionando en el panel nuevo).
- Los secretos van cifrados con una frase que eliges al exportar, de al menos 10 caracteres: las claves del Manager, las variables secretas y la clave del correo. La clave del servidor (`secret.key`) no sale de él. Sin la frase el archivo no se puede importar.
- **Importar** primero muestra qué trae el archivo: de qué servidor y fecha viene, las instancias con su carpeta (y si existe en este servidor), los usuarios y si tiene alertas. Nada cambia hasta que confirmas.
- Al importar, la configuración de este panel se reemplaza entera. Los secretos se vuelven a cifrar con la clave de este servidor, y se cierran las sesiones de los demás usuarios.
- Solo se puede importar si tu usuario está en el archivo como admin activo: si no, después no podrías volver a entrar.
- Las dos acciones piden confirmar la contraseña y quedan en el historial del panel.

El archivo no lleva las carpetas de Tomcat, las apps ni los respaldos, ni el historial del panel ni las métricas. Para mover todo a otro servidor:

1. Copia las carpetas de las instancias a la misma ruta en el servidor nuevo.
2. Exporta la configuración en el servidor viejo.
3. Importa el archivo en el panel nuevo, entrando con un usuario admin que esté en el archivo.

## Puerto de apagado desactivado

Sin servicio, el panel detiene Tomcat con `catalina stop`, que usa el puerto de apagado de `conf/server.xml`. Si está desactivado (`<Server port="-1">`):

- **Linux:** el panel le envía SIGTERM, que también lo apaga con orden.
- **Windows:** no hay forma de apagarlo con orden. El panel lo explica y ofrece forzar el cierre, que corta las aplicaciones de golpe. Para evitarlo, activa el puerto solo en el propio equipo (`<Server port="8005" address="127.0.0.1" shutdown="UNA-PALABRA-SECRETA">`) o instala Tomcat como servicio.

## Sesiones de las apps

El panel puede mostrar cuántas sesiones tiene cada app y, al hacer clic en el número, las mismas columnas que el Manager: id, tipo, idioma, usuario, creación, último acceso, tiempo usado, tiempo inactivo y TTL. Las lee con el Manager de Tomcat, así que necesita:

1. La app `manager` instalada en ese Tomcat. El instalador de Windows permite omitirla.
2. Un usuario con el rol `manager-jmx` en `conf/tomcat-users.xml`, y reiniciar Tomcat:
    ```xml
    <role rolename="manager-jmx"/>
    <user username="panel" password="UNA-CLAVE-LARGA" roles="manager-jmx"/>
    ```
3. Ese usuario y su clave en *Ajustes → Acceso al Manager*.

El usuario de cada sesión se busca en los atributos `usuario`, `Login`, `User`, `userName`, `UserName`, `Utilisateur` y `SPRING_SECURITY_LAST_USERNAME`, como hace el Manager. El idioma se busca en los atributos de Struts, Spring, JSTL y `Locale`, también como el Manager. Si la app los guarda con otro nombre, aparece un guion.

- El TTL se calcula con el `session-timeout` de la app. Si la app cambia ese tiempo en una sesión concreta, el TTL real de esa sesión es otro.
- El tipo es *Primaria* con el Manager normal de Tomcat. En un clúster JMX no dice si una sesión es copia de otro nodo, y aparece un guion.
- Del id solo se muestran los primeros 8 caracteres: con el id completo cualquiera podría entrar como ese usuario. Se detallan como máximo 100 sesiones por app, y cada consulta queda en el historial.

Desde la ventana de sesiones se puede cerrar una sesión o todas las de la app: esos usuarios tendrán que volver a entrar. Usa el mismo usuario del Manager (rol `manager-jmx`).

La clave del Manager se guarda en `panel-data/config.json`, que el panel deja legible solo por su dueño, y nunca se envía al navegador.

## Acceso desde otro equipo

Quien entra al panel puede ejecutar código en el servidor, así que no lo expongas directo a internet. Lo más simple es un túnel SSH:

```
ssh -L 9090:127.0.0.1:9090 usuario@servidor
```

Y abre http://127.0.0.1:9090 en tu equipo. Con un proxy, usa HTTPS, arranca el panel con `--trust-proxy` y desactiva el buffering en `/api/` para que la consola se vea en vivo.

### HTTPS propio

Para abrirlo en la red interna sin túnel ni proxy, el panel puede servir HTTPS él mismo. Sin estas opciones sigue en HTTP, como siempre.

- **Con tu certificado** (de tu empresa o de Let's Encrypt), en PEM y con la clave sin contraseña:
    ```
    tomcat-panel --bind 0.0.0.0:9443 --tls-cert /etc/panel/cert.pem --tls-key /etc/panel/key.pem
    ```
    El archivo del certificado puede traer la cadena completa. El navegador no muestra avisos si el nombre con el que entras está en el certificado.
- **Con uno autofirmado** que el panel genera:
    ```
    tomcat-panel --bind 0.0.0.0:9443 --tls-auto --tls-name panel.empresa.local
    ```
    Cubre `localhost`, el nombre del equipo, la IP donde escucha (con `0.0.0.0`, todas las del equipo) y cada `--tls-name`. Se guarda en `panel-data/tls/`, con la clave legible solo por el usuario del panel, y se reutiliza en cada arranque. Se genera otro si falta un nombre o si vence en menos de 30 días; dura 825 días. El navegador avisa la primera vez: antes de aceptarlo, compara la huella SHA-256 que muestra con la que el panel escribe en la terminal al arrancar.

Con HTTPS, la cookie de sesión va marcada `Secure`, y quien abra `http://` en ese puerto recibe una redirección a `https://`.

## Dejarlo como servicio

### Linux (systemd)

Primero ejecuta una vez el panel con ese usuario para obtener la contraseña:

```
sudo install -d -o tomcat /var/lib/tomcat-panel
sudo -u tomcat /opt/tomcat-panel/tomcat-panel --data /var/lib/tomcat-panel --reset-password
```

Luego crea `/etc/systemd/system/tomcat-panel.service`:

```ini
[Unit]
Description=Tomcat Panel
After=network.target

[Service]
User=tomcat
ExecStart=/opt/tomcat-panel/tomcat-panel --data /var/lib/tomcat-panel
Restart=on-failure
# Sin esto, reiniciar el panel apagaría los Tomcat que inició
KillMode=process

[Install]
WantedBy=multi-user.target
```

```
sudo systemctl enable --now tomcat-panel
```

### Windows

El ejecutable no se registra solo como servicio. Lo más simple es crearlo con [NSSM](#windows-con-nssm). También sirve el Programador de tareas con el desencadenador "Al iniciar el equipo", u otro envoltorio como WinSW: con cualquier envoltorio, desactiva la opción de cerrar los procesos hijos, o detener el panel apagaría los Tomcat que inició.

Las instancias sin `JAVA_HOME` propio usan el del entorno del panel. Si el panel no lo heredó, por ejemplo porque se abrió antes de definirlo, toma el `JAVA_HOME` (o `JRE_HOME`) guardado en las variables de Windows, primero las del usuario y después las del sistema, como haría una consola nueva. Si no hay ninguno, al iniciar avisa que falta Java y pide indicarla en *Ajustes → General*. Si el panel corre como otro usuario (SYSTEM, por ejemplo), no ve las variables de tu usuario: define `JAVA_HOME` como variable del sistema o en cada instancia.

### Windows con NSSM

[NSSM](https://nssm.cc/download) convierte cualquier ejecutable en un servicio de Windows. No viene con Windows: descarga el ZIP y copia `win64\nssm.exe` a la carpeta del panel, por ejemplo `C:\tomcat-panel`. Los pasos van en PowerShell abierto como administrador, dentro de esa carpeta.

1. Obtén la contraseña del `admin` con la misma carpeta de datos que usará el servicio. El panel la muestra y se cierra:
    ```powershell
    cd C:\tomcat-panel
    .\tomcat-panel.exe --data C:\tomcat-panel\panel-data --reset-password
    ```
2. Crea el servicio:
    ```powershell
    .\nssm.exe install TomcatPanel C:\tomcat-panel\tomcat-panel.exe --data C:\tomcat-panel\panel-data
    .\nssm.exe set TomcatPanel AppDirectory C:\tomcat-panel
    .\nssm.exe set TomcatPanel DisplayName "Tomcat Panel"
    .\nssm.exe set TomcatPanel Start SERVICE_AUTO_START
    # Sin esto, detener o reiniciar el panel apagaría los Tomcat que inició
    .\nssm.exe set TomcatPanel AppKillProcessTree 0
    ```
    Agrega al `install` las demás opciones que uses, como `--bind` o `--tls-auto`. Usa siempre rutas completas: el servicio no arranca en la carpeta desde donde lo creaste.
3. Opcional, pero útil para ver qué pasó si no arranca: guarda lo que el panel escribe en un archivo que se rota al llegar a 10 MB:
    ```powershell
    mkdir C:\tomcat-panel\logs
    .\nssm.exe set TomcatPanel AppStdout C:\tomcat-panel\logs\panel.log
    .\nssm.exe set TomcatPanel AppStderr C:\tomcat-panel\logs\panel.log
    .\nssm.exe set TomcatPanel AppRotateFiles 1
    .\nssm.exe set TomcatPanel AppRotateBytes 10485760
    ```
4. Elige con qué usuario corre. Por defecto es SYSTEM, que sirve si tus Tomcat también corren como SYSTEM, por ejemplo los instalados con el instalador de Windows. Si Tomcat corre con tu usuario, usa ese mismo:
    ```powershell
    .\nssm.exe set TomcatPanel ObjectName .\USUARIO "CONTRASEÑA"
    ```
    Con SYSTEM, recuerda que el panel no ve las variables de tu usuario (ver arriba lo de `JAVA_HOME`).
5. Inícialo y abre http://127.0.0.1:9090:
    ```powershell
    .\nssm.exe start TomcatPanel
    ```

Si prefieres una ventana, `.\nssm.exe install TomcatPanel` sin más datos abre el formulario de NSSM: llena *Path*, *Startup directory* y *Arguments* en *Application*, y en *Process* desmarca *Kill process tree*. `.\nssm.exe edit TomcatPanel` vuelve a abrirlo después.

Para el día a día:

| Para | Comando |
|---|---|
| Ver si está corriendo | `.\nssm.exe status TomcatPanel` |
| Detenerlo, iniciarlo o reiniciarlo | `.\nssm.exe stop TomcatPanel`, `start` o `restart` |
| Actualizar el panel | Detenlo, reemplaza `tomcat-panel.exe` por el nuevo e inícialo |
| Quitar el servicio | `.\nssm.exe stop TomcatPanel` y `.\nssm.exe remove TomcatPanel confirm` |

Al detenerlo, NSSM le manda Ctrl+C y el panel guarda el historial de métricas antes de salir. Los Tomcat que inició siguen corriendo. Si quieres abrirlo desde otro equipo con `--bind 0.0.0.0:PUERTO`, abre ese puerto en el Firewall de Windows y lee antes [Acceso desde otro equipo](#acceso-desde-otro-equipo).

## Tomcat que ya corre como servicio

Escribe el nombre del servicio en *Opciones avanzadas*. El panel usará `systemctl` o `sc.exe`, y su usuario necesita permiso para controlarlo. Tomcat instalado con el instalador de Windows funciona así.

Para una unidad de usuario de systemd, por ejemplo un Tomcat de SDKMAN, escribe `user:` y el nombre, como `user:tomcat`. El panel usará `systemctl --user` y no necesita permisos extra, pero debe correr con ese mismo usuario. Si el panel es un servicio del sistema, activa `sudo loginctl enable-linger USUARIO` para que el gestor de usuario siga activo sin una sesión abierta.

En Linux, si la unidad de `systemd` usa `catalina.sh run`, agrega `SuccessExitStatus=143` en `[Service]`. Sin eso, `systemd` marca el servicio como fallido cada vez que se detiene, aunque se haya detenido bien.

## Archivos del código

- `src/main.rs`: servidor web, sesión, API y logs en vivo
- `src/logs.rs`: listar, borrar y limpiar los logs, y vaciar `work/` y `temp/`
- `src/tomcat.rs`: detectar, iniciar y detener Tomcat
- `src/deploy.rs`: revisar, desplegar y restaurar WAR
- `src/versions.rs`: descargar e instalar versiones de Tomcat
- `src/upgrade.rs`: cambiar una instancia de versión de Tomcat
- `src/java.rs`: descargar Java Temurin de Adoptium
- `src/provision.rs`: crear instancias y el usuario del panel en `tomcat-users.xml`
- `src/sessions.rs`: leer sesiones con el proxy JMX del Manager
- `src/confedit.rs`: editor de archivos de configuración
- `src/users.rs`: usuarios y roles de `tomcat-users.xml`
- `src/credentials.rs`: claves con hash en el formato de Tomcat, para los que ya las usan
- `src/secrets.rs`: secretos cifrados en `config.json`
- `src/alerts.rs`: configuración de las alertas, envío por correo y monitoreo
- `src/channels.rs`: alertas por webhook (Slack, Teams, JSON)
- `src/metrics.rs`: muestras de CPU y memoria para las gráficas
- `src/tokens.rs`: tokens para desplegar desde CI/CD
- `src/transfer.rs`: exportar e importar la configuración del panel, con los secretos cifrados con una frase
- `src/settings.rs`: formulario de puertos y memoria
- `src/envvars.rs`: variables de entorno y secretos
- `src/tls.rs`: HTTPS propio
- `src/accounts.rs`: usuarios del panel, roles, contraseñas y bloqueo por intentos fallidos
- `src/audit.rs`: historial del panel por mes
- `web/`: interfaz

## Licencia

Tomcat Panel es de uso libre, con la licencia MIT más la cláusula [Commons Clause](https://commonsclause.com). El texto completo está en [LICENSE](LICENSE). En resumen:

- **Puedes** usarlo gratis, también en tu empresa para administrar sus servidores, modificarlo y compartirlo.
- **No puedes** venderlo, ni cobrar por un producto o servicio cuyo valor venga principalmente de él, como venderlo con otro nombre o cobrar por alojarlo para otros.
- Al compartirlo, o compartir una versión modificada, tienes que conservar el aviso de la licencia.

Por esa restricción no es «open source» en el sentido estricto de la OSI: es de código disponible.
