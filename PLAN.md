# Plan de Tomcat Panel

Actualizado: 2026-12-25

## Resumen

La versión 0.1 ya funciona: un panel web para administrar uno o varios Tomcat en el mismo servidor, Linux o Windows. Falta descargar e instalar Tomcat desde el panel.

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

## Pruebas

Linux está probado con Tomcat real; Windows solo en un emulador, y el control por servicio no se ha probado.

| Plataforma             | Qué se probó                                                                                                                                                                       | Pendiente                                                                                      |
| ---------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------- |
| Linux (Tomcat 10.1.63) | Dos instancias a la vez, iniciar, detener, reiniciar, forzar cierre, despliegue correcto y fallido, restauración, logs, puerto ocupado, accesos no válidos e interfaz en navegador | Aviso de puertos repetidos entre instancias                                                    |
| Windows                | Iniciar, detener, forzar cierre, despliegue y respaldo, en Wine con un Tomcat simulado                                                                                             | Probar en un Windows Server real con Tomcat real, incluido el bloqueo de archivos al desplegar |
| Servicios              | Ninguna                                                                                                                                                                            | Control con `systemctl` y con `sc.exe`                                                         |
| Tomcat 9 y 11          | Ninguna                                                                                                                                                                            | Comprobar versión, logs y detección de apps fallidas                                           |

Hay 5 pruebas automáticas (`cargo test`): lectura de `server.xml`, rutas de apps, nombres no válidos, detección de fallas y deshacer movimientos de archivos.

## Pendiente

Lo siguiente es probar en Windows real y después agregar las descargas de Tomcat.

### Fase 1: validar lo que ya existe

- [ ] Probar en Windows Server con Tomcat real
- [ ] Probar Tomcat instalado como servicio, en Linux y Windows
- [ ] Probar con Tomcat 9 y 11
- [ ] Probar el aviso de puertos repetidos
- [ ] Usarlo unos días en un servidor de pruebas antes de producción

### Fase 2: descargar e instalar Tomcat

- [ ] Listar versiones de 9, 10.1 y 11 desde `dlcdn.apache.org` y `archive.apache.org`
- [ ] Descargar con barra de progreso y verificar SHA-512
- [ ] Descomprimir `.tar.gz` en Linux y `.zip` en Windows
- [ ] Crear una instancia nueva con puertos libres asignados automáticamente
- [ ] Comprobar la versión de Java: Tomcat 9 pide 8, 10.1 pide 11 y 11 pide 17
- [ ] Avisar al pasar de 9 a 10 o superior por el cambio de `javax` a `jakarta`

### Fase 3: mejoras

- [ ] Editar puertos y memoria de una instancia desde el panel
- [ ] Descargar archivos de log
- [ ] Desplegar sin detener Tomcat, para no cortar las otras apps
- [ ] Varios usuarios con permisos distintos
- [ ] Instalar el panel como servicio de Windows sin herramientas externas
- [ ] Ejecutable de Linux compatible con distribuciones antiguas (versión `musl`)

## Riesgos y decisiones

- **Cada despliegue reinicia la instancia completa.** Las demás apps se cortan unos segundos. Se eligió así para evitar archivos bloqueados en Windows.
- **Respaldos limitados.** Se guardan los últimos 5 por app y no incluyen la base de datos ni los archivos que la app guarde dentro de su carpeta.
- **Mismo usuario que Tomcat.** Con otro usuario, el panel puede no reconocer el proceso o no tener permisos.
- **Acceso remoto.** Quien entra al panel puede ejecutar código en el servidor. Usar túnel SSH o HTTPS, nunca abierto a internet.
- **Linux reciente.** El ejecutable incluido necesita glibc 2.39, como Ubuntu 24.04. En otros sistemas hay que compilarlo ahí.
