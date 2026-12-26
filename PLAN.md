# Plan de Tomcat Panel

Actualizado: 2026-12-25

## Resumen

La versión 0.1 ya funciona: un panel web para administrar uno o varios Tomcat en el mismo servidor, Linux o Windows. Faltan varios usuarios, el editor de configuración, la descarga de Tomcat y las alertas por correo.

- **Tecnología:** Rust con Axum y Tokio. Se eligió Rust por el bajo uso de memoria.
- **Entrega:** un solo ejecutable de unos 3 MB que incluye la interfaz web.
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
| Consola              | Logs en vivo, cambio de archivo, filtro y colores para errores y avisos                                                                                 |
| Despliegue de WAR    | Sube y revisa el archivo, pide confirmación, respalda la versión actual, despliega y comprueba que la app responda. Detecta si la app falló al iniciar  |
| Vuelta atrás         | Botón para volver a la versión anterior y menú para restaurar cualquiera de los últimos 5 respaldos                                                     |
| Avisos               | Puertos repetidos entre instancias, WAR de otra versión de Tomcat (`javax` o `jakarta`) y puertos usados por un programa desconocido                    |
| Acceso               | Contraseña con Argon2, sesión de 12 horas, protección CSRF y `--reset-password`                                                                         |
| Historial            | Registra cada acción con fecha y resultado                                                                                                              |
| Interfaz             | Funciona en escritorio y móvil, con tema claro y oscuro                                                                                                 |
| Documentación        | README con uso, varias instancias, túnel SSH y servicio de `systemd`                                                                                    |
| Sesiones | Cuenta las sesiones activas de cada app y muestra el usuario, el inicio y la última actividad de cada una, con el Manager de Tomcat (rol manager-jmx) |

## Pruebas

Linux está probado con Tomcat 9, 10.1 y 11 reales; Windows solo en un emulador, y el control por servicio solo con systemctl en Linux.

| Plataforma | Qué se probó | Pendiente |
| --- | --- | --- |
| Linux (Tomcat 9.0.123, 10.1.63 y 11.0.30) | Varias instancias a la vez, también con `CATALINA_BASE` compartido; iniciar, detener, reiniciar y forzar cierre; despliegue correcto y fallido; restauración; logs en vivo; puerto ocupado; aviso de puertos repetidos; avisos de `javax` y `jakarta`; accesos no válidos e interfaz en navegador | Nada |
| Windows | Iniciar, detener, forzar cierre, despliegue y respaldo, en Wine con un Tomcat simulado | Probar en un Windows Server real con Tomcat real, incluido el bloqueo de archivos al desplegar |
| Servicios | `systemctl` con un servicio de usuario: iniciar, detener, reiniciar y desplegar | `systemctl` con un servicio del sistema y sus permisos; `sc.exe` en Windows |

Hay 5 pruebas automáticas (`cargo test`): lectura de `server.xml`, rutas de apps, nombres no válidos, detección de fallas y deshacer movimientos de archivos.

## Pendiente

Lo siguiente es probar en Windows real. Después van varios usuarios, porque cambian la sesión y la auditoría; el resto sigue en el orden de las fases.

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

### Fase 2: varios usuarios y seguridad

- [ ] Usuarios con roles: administrador (todo), operador (iniciar, detener y desplegar) y solo lectura (estado y logs)
- [ ] Permisos por instancia, para limitar a un usuario a ciertas instancias
- [ ] Cada usuario cambia su contraseña; el administrador crea, desactiva y reinicia cuentas
- [ ] Convertir la contraseña actual en el primer usuario administrador
- [ ] Bloqueo temporal tras varios inicios de sesión fallidos
- [ ] Auditoría: registrar usuario e IP en cada acción, incluidos los inicios de sesión fallidos
- [ ] Auditoría: filtrar por fecha, usuario, instancia y acción, y exportar a CSV
- [ ] Auditoría: rotar el archivo para que no crezca sin límite
- [ ] HTTPS integrado con un certificado propio, sin depender de un túnel SSH o un proxy
- [ ] Cerrar la sesión tras 30 minutos sin actividad
- [ ] Pedir otra vez la contraseña antes de iniciar, detener o reiniciar Tomcat y antes de guardar archivos de configuración
- [ ] Escribir el nombre para confirmar al quitar una instancia, un usuario o reemplazar una app
- [ ] Auditoría: un archivo por mes con retención configurable; el operador ve solo su actividad

### Fase 3: editor de configuración

- [ ] Editar `tomcat-users.xml`, `server.xml`, `context.xml` y `setenv.sh` o `setenv.bat` desde el panel
- [ ] Validar el XML antes de guardar
- [ ] Respaldar el archivo antes de cada cambio, mostrar las diferencias y permitir volver atrás
- [ ] Avisar que hay que reiniciar Tomcat para aplicar el cambio
- [ ] Pantalla para usuarios y roles de Tomcat (`manager-gui` y otros) sin editar el XML
- [ ] Editar puertos y memoria de una instancia con un formulario
- [ ] No guardar si el archivo cambió en disco desde que se abrió
- [ ] Conservar dueño, permisos, codificación (UTF-8 o ISO-8859-1) y fines de línea (LF o CRLF)
- [ ] Guardar los respaldos de configuración con permiso 600, porque suelen tener claves
- [ ] Probar la configuración con `bin/configtest` y resumir errores y avisos

### Fase 4: respaldos y restauración

- [ ] Elegir cuántos respaldos guardar por app (hoy son 5 fijos)
- [ ] Crear un respaldo manual sin desplegar
- [ ] Descargar un respaldo
- [ ] Ver cuánto espacio ocupan los respaldos y borrar los que sobren
- [ ] Exportar e importar la configuración del panel (`panel-data`) para moverlo a otro servidor o recuperarlo

### Fase 5: descargar e instalar Tomcat

- [ ] Listar versiones de 9, 10.1 y 11 desde `dlcdn.apache.org` y `archive.apache.org`
- [ ] Descargar con barra de progreso y verificar SHA-512
- [ ] Descomprimir `.tar.gz` en Linux y `.zip` en Windows
- [ ] Crear una instancia nueva con puertos libres asignados automáticamente
- [ ] Comprobar la versión de Java: Tomcat 9 pide 8, 10.1 pide 11 y 11 pide 17
- [ ] Avisar al pasar de 9 a 10 o superior por el cambio de `javax` a `jakarta`

### Fase 6: monitoreo y alertas

- [ ] Configurar SMTP desde el panel: servidor, puerto, cifrado (STARTTLS o TLS), usuario, contraseña y remitente, con botón de correo de prueba
- [ ] Alertas por correo cuando un Tomcat se cae, el disco se llena o un despliegue falla
- [ ] Elegir destinatarios y qué eventos avisan
- [ ] Alertas por webhook (Slack o Teams), opcional
- [ ] Reinicio automático opcional si un Tomcat se cae
- [ ] Gráficas de CPU, memoria y sesiones en el tiempo
- [ ] Avisar cuando el certificado de un conector HTTPS de Tomcat está por vencer

### Fase 7: automatización

- [ ] API con tokens para desplegar desde CI/CD (Jenkins, GitHub Actions)
- [ ] Desplegar el mismo WAR en varias instancias a la vez
- [ ] Programar un despliegue para una fecha y hora

### Fase 8: otras mejoras

- [ ] Descargar archivos de log
- [ ] Desplegar sin detener Tomcat, para no cortar las otras apps
- [ ] Instalar el panel como servicio de Windows sin herramientas externas
- [ ] Ejecutable de Linux compatible con distribuciones antiguas (versión `musl`)
- [ ] Detener, iniciar o recargar una sola app sin reiniciar Tomcat, con el Manager de Tomcat
- [ ] Limpiar `work/` y `temp/`, y borrar logs viejos de `logs/`
- [ ] Avisar cuando hay una versión nueva del panel
- [ ] Consola: leer `journalctl` en los Tomcat instalados como paquete
- [ ] Consola: mostrar cada excepción junto con su traza, con «solo errores», «siguiente error» y pausa
- [ ] Apps protegidas: que `/manager`, `/host-manager` y las rutas configuradas no se puedan reemplazar ni detener
- [ ] Script para instalar o actualizar el panel como servicio de Windows, que guarde el ejecutable anterior

## Riesgos y decisiones

- **Cada despliegue reinicia la instancia completa.** Las demás apps se cortan unos segundos. Se eligió así para evitar archivos bloqueados en Windows.
- **Respaldos limitados.** Se guardan los últimos 5 por app y no incluyen la base de datos ni los archivos que la app guarde dentro de su carpeta.
- **Mismo usuario que Tomcat.** Con otro usuario, el panel puede no reconocer el proceso o no tener permisos.
- **Acceso remoto.** Quien entra al panel puede ejecutar código en el servidor. Usar túnel SSH o HTTPS, nunca abierto a internet.
- **Linux reciente.** El ejecutable incluido necesita glibc 2.39, como Ubuntu 24.04. En otros sistemas hay que compilarlo ahí.
- **Credenciales guardadas.** La clave del Manager, la contraseña SMTP y los tokens de la API quedan en `panel-data`. Hay que protegerlos con permisos de archivo y no mostrarlos en la interfaz.
- **El editor de configuración da mucho poder.** Quien edita `server.xml` o `setenv` puede ejecutar código en el servidor. Solo los administradores deben poder usarlo.
