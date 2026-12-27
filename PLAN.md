# Plan de Tomcat Panel

Actualizado: 2026-12-27

## Resumen

La versión 0.1 ya funciona: un panel web para administrar uno o varios Tomcat en el mismo servidor, Linux o Windows. El objetivo es una plataforma para Tomcat, al estilo de Coolify o Jenkins: instalar versiones, crear instancias, desplegar y administrar apps desde un solo lugar. Ya descarga Tomcat, crea instancias y edita sus archivos de configuración. Ya hay formularios para los usuarios de Tomcat, los puertos, la memoria y las variables de entorno con secretos, y las apps se despliegan sin reiniciar Tomcat.

- **Tecnología:** Rust con Axum y Tokio. Se eligió Rust por el bajo uso de memoria.
- **Entrega:** un solo ejecutable de unos 6 MB que incluye la interfaz web.
- **Control de Tomcat:** con `catalina.sh` o `catalina.bat`, o con el servicio del sistema si ya está instalado así.
- **Acceso:** escucha en `127.0.0.1:9090` y pide contraseña.

## Hecho

Todo esto está en la versión 0.1 y compila para Linux y Windows.

| Área                 | Qué hace                                                                                                                                                |
| -------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Instancias           | Registra una o varias, con `CATALINA_HOME` propio o compartido (`CATALINA_BASE`), `JAVA_HOME` y opciones de Java. Lee versión y puertos de `server.xml` |
| Detección            | Encuentra los Tomcat encendidos por su proceso, aunque se hayan iniciado fuera del panel. Muestra PID, memoria y tiempo encendido                       |
| Control              | Iniciar, detener, reiniciar y forzar cierre. Tomcat sigue encendido aunque se cierre el panel. Una sola operación a la vez por instancia                |
| Seguridad al iniciar | Revisa antes si los puertos están ocupados y espera a que Tomcat responda                                                                               |
| Consola              | Logs en vivo, filtro y colores para errores y avisos. Se elige el tipo de log y, si rota por día, la fecha                                                |
| Despliegue de WAR    | Sube y revisa el archivo, pide confirmación, respalda la versión actual, despliega y comprueba que la app responda. Detecta si la app falló al iniciar  |
| Vuelta atrás         | Botón para volver a la versión anterior y menú para restaurar cualquiera de los últimos 5 respaldos                                                     |
| Avisos               | Puertos repetidos entre instancias, WAR de otra versión de Tomcat (`javax` o `jakarta`) y puertos usados por un programa desconocido                    |
| Acceso               | Usuarios con roles (admin, operador, solo lectura), contraseñas con Argon2, sesión de 12 horas, protección CSRF y `--reset-password`                    |
| Historial            | Registra cada acción con fecha y resultado; se filtra por instancia, resultado y texto                                                                  |
| Interfaz             | Funciona en escritorio y móvil, con tema claro y oscuro                                                                                                 |
| Documentación        | README con uso, varias instancias, túnel SSH y servicio de `systemd`                                                                                    |
| Sesiones | Cuenta las sesiones activas de cada app y muestra el usuario, el inicio y la última actividad de cada una, con el Manager de Tomcat (rol manager-jmx) |
| Versiones e instancias | Descarga Tomcat 9, 10.1 y 11 de Apache con SHA-512, también versiones anteriores, y Java Temurin de Adoptium. Crea instancias con puertos libres, desde cero o con una plantilla, configura el usuario del panel en `tomcat-users.xml` y cambia una instancia de versión de Tomcat |
| Archivos de configuración | Edita `conf/`, los contextos de cada app y `setenv`, con validación, diferencias antes de guardar, historial y aviso de reinicio. Crea, sube y borra archivos propios en `conf/`, como el `.properties` de una app |
| Usuarios de Tomcat | Agrega, edita y quita usuarios de `tomcat-users.xml` con casillas para los roles, sin reiniciar y sin tocar el resto del archivo |
| Variables y secretos | Variables de entorno por instancia que el panel pasa a Tomcat al iniciarlo; los secretos no vuelven al navegador ni quedan en el historial. Se pueden pegar como un `.env` y usar en server.xml y los context.xml como `${NOMBRE}` |
| Desplegar sin reiniciar | Cambia el WAR con Tomcat encendido, sigue la carga por JMX, comprueba la app y vuelve sola a la versión anterior si no arranca; si no se puede, reinicia Tomcat y dice por qué |
| Historial y control de apps | Detiene e inicia una sola app, guarda el historial de despliegues con archivo, versión del WAR, modo y resultado, deja volver a cualquier versión guardada y cierra sesiones |
| Reiniciar y quitar apps | Recarga una sola app con el Manager sin reiniciar Tomcat, y quita apps a un respaldo que se puede restaurar desde *Quitadas*, o las borra para siempre. Al registrar un Tomcat, crea el usuario del Manager en el mismo paso |
| Ajustes de la instancia | Una pestaña con nombre, carpetas, servicio, puertos de `server.xml` sin repetirlos con otras instancias, memoria y opciones de Java, y acceso al Manager. *Archivos* abre en solo lectura y la edición avanzada sigue las mismas reglas |

## Pruebas

Linux está probado con Tomcat 9, 10.1 y 11 reales; Windows solo en un emulador, y el control por servicio solo con systemctl en Linux.

| Plataforma | Qué se probó | Pendiente |
| --- | --- | --- |
| Linux (Tomcat 9.0.123, 10.1.63 y 11.0.30) | Varias instancias a la vez, también con `CATALINA_BASE` compartido; iniciar, detener, reiniciar y forzar cierre; despliegue correcto y fallido; restauración; logs en vivo; puerto ocupado; aviso de puertos repetidos; avisos de `javax` y `jakarta`; accesos no válidos e interfaz en navegador | Nada |
| Windows | Iniciar, detener, forzar cierre, despliegue y respaldo, en Wine con un Tomcat simulado | Probar en un Windows Server real con Tomcat real, incluido el bloqueo de archivos al desplegar |
| Servicios | `systemctl` con un servicio de usuario: iniciar, detener, reiniciar y desplegar | `systemctl` con un servicio del sistema y sus permisos; `sc.exe` en Windows |

Hay 63 pruebas automáticas (`cargo test`): lectura de `server.xml`, rutas de apps, nombres no válidos, detección de fallas, deshacer movimientos de archivos, sesiones, descargas, creación de instancias, el editor de configuración, los usuarios de Tomcat, los puertos y la memoria, las variables de entorno y los permisos de cada rol, el bloqueo por intentos fallidos, el acceso por instancia, las acciones delicadas, el historial por mes con su CSV, el certificado de HTTPS, el resumen del configtest, las claves con hash comparadas con las de Tomcat, el cifrado de los secretos, la configuración de las alertas, el límite del reinicio automático, el promedio de las métricas, la lectura de certificados, el listado de versiones de Apache, el cambio de versión de una instancia, la Java descargada, las plantillas y las variables en los archivos de conf/.

## Pendiente

La Fase 2 está completa: versiones anteriores de Tomcat, cambiar una instancia de versión, Java propia y plantillas. Las fases 3 y 5 están completas. Ya están las pantallas de usuarios y roles de Tomcat, de puertos y memoria y de variables de entorno con secretos. La Fase 5 está hecha: las apps se despliegan, detienen y restauran sin reiniciar Tomcat, con historial por app. El MVP de la Fase 4 está hecho: usuarios del panel con roles y el usuario en los historiales. También están los permisos por instancia, el bloqueo tras intentos fallidos, el cierre por inactividad y la IP en el historial. También se pueden desactivar cuentas, las acciones delicadas piden otra vez la contraseña y las destructivas piden escribir el nombre. El historial se filtra en el servidor, se exporta a CSV y se guarda por mes con retención configurable. También sirve HTTPS propio, con tu certificado o uno autofirmado. Solo el admin ve la actividad de todos; los demás, la suya. Cada usuario ve un tour de bienvenida la primera vez. La Fase 4 está completa. Las pruebas en Windows real de la Fase 1 siguen pendientes y se pueden hacer en paralelo.

### Fase 1: validar lo que ya existe

- [ ] Probar en Windows Server con Tomcat real
- [ ] Probar Tomcat instalado como servicio, en Linux y Windows
- [x] Probar con Tomcat 9 y 11
- [x] Probar el aviso de puertos repetidos
- [ ] Usarlo unos días en un servidor de pruebas antes de producción
- [x] Explicar por qué no se detuvo cuando el puerto de apagado está desactivado (`<Server port="-1">`) y cómo evitarlo, sobre todo en Windows
- [x] Aceptar unidades de usuario de systemd con el prefijo `user:` (por ejemplo `user:tomcat`)
- [ ] Documentar el permiso para controlar un servicio del sistema: regla de polkit, o `sudo -n` si `systemctl` lo rechaza
- [ ] Documentar qué cambia en Windows cuando el panel corre como LocalSystem: variables, unidades de red, OneDrive y dueño de los archivos

### Fase 2: versiones de Tomcat e instancias

MVP:

- [x] Listar la última versión de Tomcat 9, 10.1 y 11 desde `dlcdn.apache.org`
- [x] Descargar con barra de progreso, verificar SHA-512 y descomprimir el `.zip` de Apache, el mismo en Linux y Windows, en la carpeta del panel
- [x] Ver las versiones instaladas y borrar las que ninguna instancia usa
- [x] Crear una instancia desde una versión instalada: `CATALINA_BASE` propio, puertos libres, puerto de apagado solo en 127.0.0.1 y AJP desactivado
- [x] Al crearla, escribir en `tomcat-users.xml` un usuario del panel con clave aleatoria y los roles `manager-script` y `manager-jmx`
- [x] En una instancia existente, elegir entre configurar ese usuario automáticamente (con respaldo de `tomcat-users.xml`) o escribir uno propio
- [x] Comprobar la versión de Java: Tomcat 9 pide 8, 10.1 pide 11 y 11 pide 17

Después del MVP:

- [x] Elegir versiones anteriores desde `archive.apache.org`
- [x] Cambiar una instancia a otra versión de Tomcat, avisando del cambio de `javax` a `jakarta` al pasar de 9 a 10 o superior: los archivos de `conf/` sin cambios pasan a los de la versión nueva, los cambiados se conservan, el Manager se reemplaza, con respaldo en `.panel-upgrade` y configtest al final
- [x] Descargar Java (Eclipse Temurin JRE de Adoptium, con SHA-256) para no depender de la del servidor, y elegirla como JAVA_HOME
- [x] Plantillas de instancia con versión, memoria, opciones y puertos de Java predefinidos

### Fase 3: configuración, variables y secretos

Primero un editor de archivos, que sirve para todo; después formularios para lo más común. Los formularios cambian solo la parte que tocan, así que se puede pasar del uno al otro sin perder nada.

MVP:

- [x] Editar los archivos de `conf/`, los contextos de cada app (`conf/Catalina/localhost`) y `setenv.sh` o `setenv.bat` desde el panel
- [x] Validar el XML antes de guardar y señalar la línea con el error; en `server.xml`, comprobar además que tenga `Service`, `Engine`, `Host` y conectores sin puertos repetidos
- [x] Respaldar el archivo antes de cada cambio, mostrar las diferencias y permitir volver atrás
- [x] Avisar qué pasa al guardar: reiniciar Tomcat, o que Tomcat lo vuelve a leer solo (`tomcat-users.xml`, `web.xml` y contextos)
- [x] No guardar si el archivo cambió en disco desde que se abrió
- [x] Conservar dueño, permisos, codificación (UTF-8 o ISO-8859-1) y fines de línea (LF o CRLF)
- [x] Guardar los respaldos de configuración con permiso 600, porque suelen tener claves

Después del MVP:

- [x] Pantalla para usuarios y roles de Tomcat (`manager-gui` y otros) sin editar el XML
- [x] Guardar las claves de Tomcat con hash (`CredentialHandler`) y poder cambiarlas también en ese caso: instancias nuevas con hash y un botón para pasar las existentes
- [x] Editar puertos y memoria de una instancia con un formulario
- [x] Juntar en *Ajustes* todo lo configurable de una instancia (general, puertos, opciones de Java, acceso al Manager, quitar) y dejar *Archivos* como visor, con edición avanzada a propósito y las mismas reglas que los formularios
- [x] Variables de entorno y secretos por instancia, sin editar archivos a mano
- [x] Cifrar los secretos guardados con una clave aparte del archivo de configuración: AES-256-GCM, clave en `panel-data/secret.key` o en `--key-file`
- [x] Usar las variables dentro de `context.xml` (`${DB_CLAVE}` en un `Resource`), con `EnvironmentPropertySource`: una casilla por instancia, la lista de los `${NOMBRE}` usados en conf/ con los que faltan, y el panel también los resuelve para leer los puertos
- [x] Crear, subir y borrar archivos propios en `conf/` (la configuración que leen las apps, como un `.properties`), sin cambiar su codificación
- [x] Probar la configuración con `catalina configtest` antes de cada reinicio y a pedido, con los errores resumidos y la línea donde están
- [x] Colores en el editor para XML, `.properties`, `setenv`, `.policy`, JSON, YAML e `.ini`, sin bibliotecas externas
- [x] Búsqueda en el editor, con reemplazo en modo edición

### Fase 4: varios usuarios y seguridad

- [x] Usuarios con roles: administrador (todo), operador (iniciar, detener y desplegar) y solo lectura (estado y logs). El servidor revisa el rol en cada petición
- [x] Permisos por instancia, para limitar a un usuario a ciertas instancias (no las ve, el servidor le niega el acceso y no ve sus eventos)
- [x] Cada usuario cambia su contraseña; el administrador crea, borra y restablece cuentas con una contraseña temporal que hay que cambiar al entrar
- [x] Desactivar una cuenta sin borrarla (conserva rol e instancias; siempre queda un admin activo)
- [x] Convertir la contraseña actual en el primer usuario administrador
- [x] Bloqueo temporal tras varios inicios de sesión fallidos: 5 por usuario e IP, o 20 por IP, bloquean 15 minutos
- [x] Cerrar la sesión tras 30 minutos sin actividad (las consultas automáticas no cuentan)
- [x] Pedir otra vez la contraseña antes de acciones delicadas: detener o reiniciar Tomcat, quitar una instancia, borrar una app para siempre, borrar archivos de conf, cambiar variables y tocar usuarios del panel. Vale 5 minutos
- [x] Escribir el nombre para confirmar al quitar una instancia, borrar una app para siempre o borrar un usuario del panel
- [x] Auditoría: registrar el usuario en cada acción, incluidos los inicios de sesión fallidos, y en el historial de despliegues
- [x] Auditoría: registrar también la IP (con `--trust-proxy`, la de `X-Forwarded-For`)
- [x] Auditoría: filtrar por fecha, usuario, instancia, resultado y texto (en el servidor, en todos los meses), y exportar a CSV
- [x] Auditoría: un archivo por mes con retención configurable (siempre, o de 3 a 36 meses)
- [x] Auditoría: el operador y el visor ven solo su actividad; el admin ve la de todos
- [x] Tour de bienvenida la primera vez que entra cada usuario, según su rol, con opción de verlo otra vez
- [x] HTTPS integrado, sin depender de un túnel SSH o un proxy: con tu certificado (`--tls-cert`, `--tls-key`) o con uno autofirmado que genera el panel (`--tls-auto`)

### Fase 5: apps sin reiniciar Tomcat

- [x] Recargar una sola app con el Manager de Tomcat
- [x] Quitar una app con confirmación, a un respaldo que se puede restaurar desde *Quitadas*, o borrarla para siempre
- [x] Detener e iniciar una sola app con el Manager de Tomcat
- [x] Desplegar y restaurar sin detener Tomcat, para no cortar las otras apps, con vuelta atrás automática si la versión nueva no arranca
- [x] Historial de despliegues por app: qué archivo y versión, cuándo, cómo y con qué resultado, con volver a cualquier versión guardada (el "quién" llega con los usuarios de la Fase 4)
- [x] Apps protegidas: `manager` y `host-manager` no se reemplazan, restauran, reinician, detienen ni quitan
- [x] Elegir otras apps protegidas desde el panel, por instancia y solo un admin: tampoco las cambia un token de CI/CD ni un despliegue en varias instancias
- [x] Cerrar sesiones de una app desde la ventana de sesiones, una o todas

### Fase 6: respaldos y restauración

- [x] Elegir cuántos respaldos guardar por app (por defecto 5, entre 1 y 50)
- [x] Crear un respaldo manual sin desplegar
- [x] Descargar un respaldo
- [x] Ver cuánto espacio ocupan los respaldos y borrar los que sobren
- [x] Exportar e importar la configuración del panel para moverlo a otro servidor o recuperarlo, con los secretos cifrados con una frase

### Fase 7: despliegue continuo

- [x] API con tokens para desplegar desde CI/CD (Jenkins, GitHub Actions), con vuelta atrás automática si falla
- [ ] Webhook que reciba un WAR o la señal de una versión nueva
- [ ] Compilar desde Git con Maven o Gradle y desplegar el resultado
- [x] Desplegar el mismo WAR en varias instancias a la vez, desde el panel o con un token, en orden y deteniéndose si una falla
- [ ] Programar un despliegue para una fecha y hora

### Fase 8: monitoreo y alertas

- [x] Configurar SMTP desde el panel: servidor, puerto, cifrado (STARTTLS o TLS), usuario, contraseña y remitente, con botón de correo de prueba
- [x] Alertas por correo cuando un Tomcat se cae (y cuando vuelve), no arranca, el disco se llena o un despliegue falla
- [x] Elegir destinatarios y qué eventos avisan
- [x] Alertas por webhook (Slack, Teams o JSON propio) y por Telegram, con prueba por canal y los tokens cifrados
- [x] Reinicio automático opcional si un Tomcat se cae, y encender las instancias al iniciar el panel
- [x] Gráficas de CPU y memoria en el tiempo (1, 6 o 24 horas)
- [x] Gráfica de sesiones en el tiempo, con el detalle por app
- [x] Página Recursos con el consumo de todas las instancias: memoria apilada y CPU por instancia
- [x] Historial de métricas guardado en un archivo (24 horas como máximo)
- [x] Avisar cuando el certificado de un conector HTTPS de Tomcat está por vencer

### Fase 9: otras mejoras

- [x] Descargar archivos de log, uno por uno, también los comprimidos
- [ ] Consola: leer `journalctl` en los Tomcat instalados como paquete
- [x] Consola: mostrar cada excepción junto con su traza, con «solo errores», «siguiente error» y pausa: cada mensaje es un bloque con su traza (las primeras líneas de cada «Caused by» y el resto a un clic), el filtro de texto busca en el bloque entero, N y Mayús + N saltan entre errores, y en pausa las líneas nuevas se guardan hasta reanudar
- [x] Limpiar `work/` y `temp/`, y borrar logs viejos de `logs/`, a mano o solos cada cierto número de días
- [ ] Instalar el panel como servicio de Windows sin herramientas externas
- [ ] Script para instalar o actualizar el panel como servicio de Windows, que guarde el ejecutable anterior
- [x] Ejecutable de Linux compatible con distribuciones antiguas (versión `musl`), con `scripts/build.sh` que compila Linux y Windows desde Linux
- [ ] Avisar cuando hay una versión nueva del panel

## Riesgos y decisiones

- **Algunos despliegues reinician la instancia completa.** Lo normal es desplegar sin reiniciar Tomcat, pero si falta el acceso al Manager, el `Host` tiene `autoDeploy="false"`, la app es solo una carpeta o algo falla antes de tocar la app, el panel reinicia Tomcat y las demás apps se cortan unos segundos.
- **Respaldos limitados.** Se guardan 5 por app, o los que se elijan entre 1 y 50. No incluyen la base de datos ni los archivos que la app guarde dentro de su carpeta expandida, que además se pierden al desplegar.
- **Mismo usuario que Tomcat.** Con otro usuario, el panel puede no reconocer el proceso o no tener permisos.
- **Acceso remoto.** Quien entra al panel puede ejecutar código en el servidor. Usar túnel SSH o HTTPS, nunca abierto a internet.
- **Ejecutable de Linux.** El normal (`-l`) solo corre con la glibc del equipo donde se compiló o una más nueva. Para servidores conviene el estático (`-m`, con musl), que corre en cualquier distribución, también las antiguas.
- **Credenciales guardadas.** La clave del Manager, la contraseña SMTP, la URL del webhook, el token del bot de Telegram y los tokens de la API quedan en `panel-data`. Hay que protegerlos con permisos de archivo y no mostrarlos en la interfaz.
- **El editor de configuración da mucho poder.** Quien edita `server.xml` o `setenv` puede ejecutar código en el servidor. Solo los administradores deben poder usarlo.
